<!-- Downloads tab. -->
<script lang="ts">
  import EmptyState from "../components/EmptyState.svelte";
  import { downloads } from "../state/downloads.svelte.ts";
  import { ui } from "../state/ui.svelte.ts";
  import DownloadRow from "./DownloadRow.svelte";
</script>

<div class="page-head">
  <div>
    <h2>Downloads</h2>
    <p>Stopped or failed ones pick up where they left off when you resume them.</p>
  </div>
  <button class="btn" onclick={() => ui.attempt(() => downloads.clearFinished())}>Clear finished</button>
</div>

{#if !downloads.jobs.length}
  <EmptyState doodle="download" title="Nothing downloading" text="Models you save from Browse show up here."
              action={{ tab: "browse", label: "Browse models" }} />
{:else}
  <div class="list sk">
    {#each downloads.jobs as job (job.id)}<DownloadRow {job} />{/each}
  </div>
{/if}
