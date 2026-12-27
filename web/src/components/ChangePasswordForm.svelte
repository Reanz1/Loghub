<script lang="ts">
  import type { Snippet } from 'svelte';
  import { authErrorText } from '../lib/format';
  import { session } from '../lib/stores/session.svelte';

  interface Props {
    /** False after signing in with a temporary password. */
    needsCurrent: boolean;
    class?: string;
    submitLabel: string;
    onchanged?: () => void;
    children?: Snippet;
  }
  let { needsCurrent, class: cls, submitLabel, onchanged, children }: Props = $props();

  let current = $state('');
  let next = $state('');
  let confirm = $state('');
  let error = $state<string | null>(null);
  let done = $state(false);
  let busy = $state(false);

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    error = null;
    done = false;
    if (next !== confirm) {
      error = 'The new passwords do not match.';
      return;
    }
    busy = true;
    try {
      await session.changePassword(next, needsCurrent ? current : undefined);
      current = next = confirm = '';
      done = true;
      onchanged?.();
    } catch (err) {
      error = authErrorText(err);
    } finally {
      busy = false;
    }
  }
</script>

<form class={cls} onsubmit={submit}>
  {@render children?.()}
  <!-- Tells password managers which login the new password belongs to. -->
  <label for="cp-username">Username</label>
  <input id="cp-username" type="text" value={session.username} autocomplete="username" readonly />
  {#if needsCurrent}
    <label for="cp-current">Current password</label>
    <input id="cp-current" type="password" bind:value={current} autocomplete="current-password" required />
  {/if}
  <label for="cp-new">New password (at least 12 characters)</label>
  <input id="cp-new" type="password" bind:value={next} autocomplete="new-password" minlength="12" required />
  <label for="cp-confirm">Confirm new password</label>
  <input id="cp-confirm" type="password" bind:value={confirm} autocomplete="new-password" minlength="12" required />
  {#if error}<p role="alert" class="error">{error}</p>{/if}
  {#if done}<p role="status">Password changed. Other browsers are signed out.</p>{/if}
  <p><button type="submit" class="btn btn-primary" disabled={busy}>{submitLabel}</button></p>
</form>
