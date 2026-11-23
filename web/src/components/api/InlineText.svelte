<script lang="ts">
  /* Text from the OpenAPI document with its `backtick` spans as <code>; never HTML. */
  import { inlineCode } from '../../lib/apiDocs';

  let { text }: { text: string } = $props();
</script>

{#each inlineCode(text) as seg, i (i)}{#if seg.code}<code>{seg.text}</code>{:else}{seg.text}{/if}{/each}
