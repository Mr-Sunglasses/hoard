<!-- One download: progress, speed, stop and resume. -->
<script lang="ts">
  import Avatar from "../components/Avatar.svelte";
  import Icon from "../components/Icon.svelte";
  import RepoName from "../components/RepoName.svelte";
  import * as format from "../lib/format.ts";
  import type { Job } from "../lib/types.ts";
  import { downloads, isActive } from "../state/downloads.svelte.ts";
  import { ui } from "../state/ui.svelte.ts";

  let { job }: { job: Job } = $props();

  let busy = $state(false);

  const done = $derived(Math.min(job.done_bytes, job.total_bytes));
  const percent = $derived(job.total_bytes ? (done / job.total_bytes) * 100 : 0);
  const rate = $derived(downloads.rates[job.id] ?? 0);
  const timeLeft = $derived(rate ? format.duration((job.total_bytes - done) / rate) : "");

  const clock = (iso: string) => new Date(iso).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });

  async function act(action: () => Promise<void>, message: string) {
    busy = true;
    await ui.attempt(async () => {
      await action();
      ui.toast(message);
    });
    busy = false;
  }

  const stop = () => act(() => downloads.stop(job), "Download stopped");
  const resume = () => {
    const version = { revision: job.revision, commit: job.pinned ? job.sha : undefined };
    return act(() => downloads.start(job.repo_id, job.include, version), `Resuming ${job.repo_id}`);
  };
</script>

<div class="item">
  <div class="row">
    <Avatar repoId={job.repo_id} />
    <div class="row-main">
      <div class="name"><RepoName repoId={job.repo_id} /></div>
      <div class="sub">
        {@render status()}
        {#if job.demand}<span class="tag" title="A program on another computer needs files of this model">asked for by a program</span>{/if}
        <span>{job.status === "queued" ? "" : `${format.bytes(done)} of `}{format.bytes(job.total_bytes)}</span>
        <span class="wide-only">{job.file_count} {job.file_count === 1 ? "file" : "files"}</span>
      </div>
      {#if job.status === "downloading"}
        <div class={["progress sk", percent < 0.5 && "waiting"]}><div style:width="{percent}%"></div></div>
      {/if}
    </div>
    <div class="row-side">
      {#if isActive(job)}
        <button class="btn sm danger" disabled={busy} onclick={stop}>{job.status === "queued" ? "Cancel" : "Stop"}</button>
      {:else if job.status !== "done"}
        <button class="btn sm" disabled={busy} onclick={resume}><Icon name="retry" />Resume</button>
      {/if}
    </div>
  </div>
</div>

{#snippet status()}
  {#if job.status === "downloading"}
    <span class="tag hl">{percent.toFixed(0)}%</span>
    <span>
      {#if job.demand && done === job.total_bytes}waiting for more files
      {:else}{rate ? `${format.bytes(rate)}/s` : "warming up…"}{/if}
    </span>
    {#if timeLeft}<span>~{timeLeft} left</span>{/if}
  {:else if job.status === "queued"}
    <span class="tag">waiting for a free slot</span>
  {:else if job.status === "retrying"}
    <span class="tag warn"><Icon name="retry" />{job.retry_at ? `retrying at ${clock(job.retry_at)}` : "retrying soon"}</span>
    <span class="error-text" title={job.error}>{job.error}</span>
  {:else if job.status === "done"}
    <span class="tag ok"><Icon name="check" />saved</span><span>{format.ago(job.finished_at)}</span>
  {:else if job.status === "cancelled"}
    <span class="tag warn">stopped</span>
  {:else}
    <span class="tag danger">failed</span>
    <span class="error-text" title={job.error}>{job.error}</span>
  {/if}
{/snippet}
