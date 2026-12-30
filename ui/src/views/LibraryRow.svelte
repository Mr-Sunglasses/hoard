<!-- One saved model: its tags and actions, and its files when opened. -->
<script lang="ts">
  import Avatar from "../components/Avatar.svelte";
  import ErrorBox from "../components/ErrorBox.svelte";
  import Icon from "../components/Icon.svelte";
  import PickleTag from "../components/PickleTag.svelte";
  import RepoName from "../components/RepoName.svelte";
  import { errorText } from "../lib/api.ts";
  import * as format from "../lib/format.ts";
  import { isWeight } from "../lib/models.ts";
  import type { FileEntry, Model } from "../lib/types.ts";
  import { library } from "../state/library.svelte.ts";
  import { ui } from "../state/ui.svelte.ts";
  import FileCheckBox from "./FileCheckBox.svelte";
  import LoadElsewhere from "./LoadElsewhere.svelte";
  import Versions from "./Versions.svelte";

  let { model }: { model: Model } = $props();

  let open = $state(false);
  let busy = $state(false);
  let files = $state.raw<FileEntry[] | null>(null);
  let filesError = $state("");

  const update = $derived(library.updateOf(model));
  const unfinished = $derived(model.incomplete && !model.downloading);

  // Read the list when the row opens, and again whenever the library was reloaded.
  $effect(() => {
    if (!open) return;
    let outdated = false;
    library.files(model.name).then(
      (list) => { if (!outdated) { files = list; filesError = ""; } },
      (error) => { if (!outdated) filesError = errorText(error); },
    );
    return () => { outdated = true; };
  });

  function onclick(event: MouseEvent) {
    // The buttons on the right do their own thing.
    if (!(event.target as Element).closest(".row-side .btn")) open = !open;
  }

  async function resume() {
    busy = true;
    await ui.attempt(async () => {
      await library.update(model.name);
      ui.toast(`Resuming ${model.repo_id}`);
    });
    busy = false;
  }

  const oldVersions = (count: number) => `${count} old version${count > 1 ? "s" : ""}`;

  async function remove() {
    const { name, repo_id, version_count: versions } = model;
    const what = format.bytes(model.size + model.version_bytes) + (versions ? `, with ${oldVersions(versions)}` : "");
    const gone = model.upstream?.gone_since ? " It's no longer on Hugging Face, so you may not get it back." : "";
    const confirmed = await ui.ask({
      title: "Throw this one out?",
      subject: repo_id,
      message: `(${what}) will be deleted from the disk for good.${gone}`,
      confirmLabel: "Delete it",
    });
    if (!confirmed) return;
    await ui.attempt(async () => {
      await library.delete(name);
      ui.toast(`Deleted ${repo_id}`);
    });
  }
</script>

<div class={["item", open && "open"]}>
  <!-- The whole row is a big click target; the name is the real button, for the keyboard. -->
  <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
  <div class="row clickable" {onclick}>
    <Icon name="chev" />
    <Avatar repoId={model.repo_id} />
    <div class="row-main">
      <button class="name" aria-expanded={open}><RepoName repoId={model.repo_id} /></button>
      <div class="sub">
        <span class="narrow-only"><b>{format.bytes(model.size)}</b></span>
        {#each model.formats as name (name)}<span class="tag blue">{name}</span>{/each}
        {@render tags()}
        {#if model.note}<span class="row-note" title={model.note}>{model.note}</span>{/if}
        {#if model.pipeline_tag}<span>{format.taskName(model.pipeline_tag)}</span>{/if}
        <span>{model.file_count} {model.file_count === 1 ? "file" : "files"}</span>
        {#if model.version_count}
          <span title="The space they take on top of the current version">
            {oldVersions(model.version_count)} (+{format.bytes(model.version_bytes)})
          </span>
        {/if}
        {#if model.license}<span class="wide-only">{model.license}</span>{/if}
        {#if model.downloaded_at}
          <span class="wide-only" title={model.downloaded_at}>saved {format.ago(model.downloaded_at)}</span>
        {/if}
      </div>
    </div>
    <div class="row-side">
      <span class="row-size">{format.bytes(model.size)}</span>
      {@render actions()}
    </div>
  </div>
  {#if open}{@render fileList()}{/if}
</div>

{#snippet tags()}
  {#if model.downloading}
    <span class="tag hl">downloading…</span>
  {:else}
    {#if model.incomplete}
      <span class="tag danger" title="The last download didn't finish. Resume it to complete the files.">unfinished</span>
    {/if}
    {#if model.partial_bytes}
      <span class="tag" title="Kept so the download can continue">{format.bytes(model.partial_bytes)} part-downloaded</span>
    {/if}
  {/if}
  {#if update === "checking"}<span class="tag">checking…</span>
  {:else if update === "gone"}
    <span class="tag danger" title="Deleted, taken down or made private. Your copy still works. Noticed {format.ago(model.upstream?.gone_since)}.">
      gone from Hugging Face
    </span>
  {:else if update === "available"}<span class="tag warn">update available!</span>
  {:else if update === "current"}<span class="tag ok"><Icon name="check" />up to date</span>
  {:else if typeof update === "object"}<span class="tag danger" title={update.error}>check failed</span>{/if}
  {#if model.pinned}
    <span class="tag blue" title={update === "held"
      ? "There's a newer version on Hugging Face. Unpin this one to update."
      : "Stays at this version until you unpin it"}><Icon name="pin" />pinned</span>
  {/if}
  {#if model.auto_update}<span class="tag" title="Hoard fetches new versions by itself"><Icon name="refresh" />updates itself</span>{/if}
  {#if model.upstream?.moved_to}
    <span class="tag" title="On Hugging Face it's now called {model.upstream.moved_to}">renamed</span>
  {/if}
  {#if !model.managed}
    <span class="tag" title="This folder was added by hand, not downloaded through Hoard">added by hand</span>
  {/if}
  {#if model.include}<span class="tag" title="Only some files of this repo were saved">partial</span>{/if}
  {#if model.pickle}<PickleTag />{/if}
{/snippet}

{#snippet actions()}
  {#if unfinished}
    <button class="btn sm primary" disabled={busy} onclick={resume}><Icon name="retry" />Resume</button>
  {:else if update === "available"}
    <button class="btn sm primary" onclick={() => { ui.updating = model; }}><Icon name="down" />Update</button>
  {:else if model.managed && !model.incomplete}
    <button class="btn sm ghost icon wide-only" title="Check for update" disabled={update === "checking"}
            onclick={() => library.checkForUpdate(model.name)}><Icon name="refresh" /></button>
  {/if}
  {#if model.managed}
    <a class="btn sm ghost icon wide-only" href="https://huggingface.co/{model.repo_id}" target="_blank" rel="noopener"
       title="Open on Hugging Face"><Icon name="ext" /></a>
  {/if}
  <button class="btn sm ghost icon danger" title="Delete" disabled={model.downloading} onclick={remove}>
    <Icon name="trash" />
  </button>
{/snippet}

{#snippet fileList()}
  <div class="files">
    {#if filesError}
      <ErrorBox message={filesError} />
    {:else if !files}
      <div class="hint">loading…</div>
    {:else}
      <div class="hint mono">{library.dir}/{model.name}/</div>
      {#each files as file (file.path)}
        <div class={["file-row", isWeight(file.path) && "weight"]}>
          <Icon name={isWeight(file.path) ? "cube" : "file"} />
          <span class="path mono">{file.path}</span>
          {#if file.pickle}<PickleTag />{/if}
          <span class="size">{format.bytes(file.size)}</span>
        </div>
      {:else}
        <div class="hint">empty folder</div>
      {/each}
      {#if model.managed && !model.incomplete && !model.downloading}<FileCheckBox {model} />{/if}
      {#if model.sha || model.version_count}<Versions {model} />{/if}
      {#if !model.incomplete && files.length}<LoadElsewhere {model} />{/if}
    {/if}
  </div>
{/snippet}
