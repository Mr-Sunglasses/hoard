<!-- Round hand-drawn avatar with the org's first letter; color derived from the name. -->
<script lang="ts">
  import { splitRepoId } from "../lib/format.ts";

  let { repoId }: { repoId: string } = $props();

  const org = $derived(splitRepoId(repoId)[0] || repoId);
  const hue = $derived([...org].reduce((hue, char) => (hue * 31 + char.charCodeAt(0)) % 360, 0));
</script>

<div class="avatar" style:--h={hue} aria-hidden="true">{org[0] || "?"}</div>
