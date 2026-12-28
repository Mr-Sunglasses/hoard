<!-- Under a model's files: compare them with Hugging Face's checksums, and repair what's damaged. -->
<script lang="ts">
  import Icon from "../components/Icon.svelte";
  import Notice from "../components/Notice.svelte";
  import type { Model } from "../lib/types.ts";
  import { isRunning, library } from "../state/library.svelte.ts";
  import { ui } from "../state/ui.svelte.ts";

  let { model }: { model: Model } = $props();

  let busy = $state(false);
  const check = $derived(library.checks[model.name]);
  const percent = $derived(check?.total_bytes ? (check.checked_bytes / check.total_bytes) * 100 : 0);

  const start = () => ui.attempt(() => library.checkFiles(model.name));

  async function repair() {
    busy = true;
    await ui.attempt(async () => {
      await library.repair(model.name);
      ui.toast(`Downloading the damaged files of ${model.repo_id} again`);
    });
    busy = false;
  }
</script>

<div class="verify">
  {#if !check}
    {@render startButton("Check files")}
    <span class="hint">re-reads every file and compares it with Hugging Face's checksums</span>
  {:else if isRunning(check)}
    <span class="hint">
      {check.status === "waiting" ? "waiting for another check to finish…" : `checking… ${percent.toFixed(0)}%`}
    </span>
    <div class={["progress sk", percent < 0.5 && "waiting"]}><div style:width="{percent}%"></div></div>
  {:else if check.status === "error"}
    <Notice kind="danger" icon="alert">Couldn't check: {check.error}</Notice>
    {@render startButton("Try again")}
  {:else if !check.problems.length}
    <Notice kind="ok" icon="check">All {check.file_count} files match Hugging Face.</Notice>
    {@render startButton("Check again")}
  {:else}
    <Notice kind="danger" icon="alert">
      <b>{check.problems.length} of {check.file_count} files have a problem:</b>
      <ul class="problems">
        {#each check.problems as { path, issue } (path)}<li><span class="mono">{path}</span>: {issue}</li>{/each}
      </ul>
      <button class="btn sm primary" disabled={busy} onclick={repair}><Icon name="down" />Download them again</button>
    </Notice>
  {/if}
</div>

{#snippet startButton(label: string)}
  <button class="btn sm" onclick={start}><Icon name="check" />{label}</button>
{/snippet}
