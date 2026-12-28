<!-- "org / name" with the org dimmed. -->
<script lang="ts">
  import { splitRepoId } from "../lib/format.ts";

  let { repoId }: { repoId: string } = $props();

  const [org, name] = $derived(splitRepoId(repoId));
</script>

<!-- In quotes, or Svelte would drop the space after the slash. -->
{#if org}<span class="org">{`${org} / `}</span>{/if}{name}
