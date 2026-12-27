<script lang="ts">
  /* API tokens outlive a password change, so say so. */
  import { plural } from '../lib/format';

  let { count }: { count: number } = $props();
</script>

{#if count > 0}
  <p role="status">
    You have {plural(count, 'API token')}. If someone else may have had access, revoke {count === 1 ? 'it' : 'them'} on the
    <a href="/connect" data-nav>API page</a>.
  </p>
{/if}
