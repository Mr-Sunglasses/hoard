<!-- Before an update: what changes, and whether to keep the version it replaces. -->
<script lang="ts">
  import ErrorBox from "../components/ErrorBox.svelte";
  import Icon from "../components/Icon.svelte";
  import Loading from "../components/Loading.svelte";
  import { errorText } from "../lib/api.ts";
  import * as format from "../lib/format.ts";
  import type { Change, Changes, Model } from "../lib/types.ts";
  import { library } from "../state/library.svelte.ts";
  import { ui } from "../state/ui.svelte.ts";

  const MAX_COMMITS = 5;

  let { model }: { model: Model } = $props();

  let changes = $state.raw<Changes | null>(null);
  let error = $state("");
  let keep = $state(library.keepsVersions);
  let starting = $state(false);

  // The dialog is made anew for every update, so this runs once.
  $effect(() => {
    library.changes(model.name).then(
      (found) => { changes = found; },
      (e) => { error = errorText(e); },
    );
  });

  /** What the old version takes up once it's kept. */
  const keptBytes = $derived(
    changes ? [...changes.changed, ...changes.removed].reduce((sum, c) => sum + (c.old_size ?? c.size), 0) : 0,
  );
  const losesFiles = $derived(!!changes && (!changes.known || changes.changed.length + changes.removed.length > 0));

  const size = (change: Change) =>
    change.old_size === undefined || change.old_size === change.size
      ? format.bytes(change.size)
      : `${format.bytes(change.old_size)} → ${format.bytes(change.size)}`;

  async function update() {
    starting = true;
    await ui.attempt(async () => {
      await library.update(model.name, losesFiles ? keep : undefined);
      ui.toast(`Updating ${model.repo_id}`);
      ui.updating = null;
    });
    starting = false;
  }
</script>

<h3>Update this model?</h3>
{#if error}
  <ErrorBox message={error} />
{:else if !changes}
  <Loading text="comparing the versions" />
{:else}
  <p>
    <b>{model.repo_id}</b> goes from <span class="mono">{model.sha?.slice(0, 7) ?? "an unknown version"}</span> to
    <span class="mono">{changes.sha.slice(0, 7)}</span>.
    {changes.download_bytes ? `${format.bytes(changes.download_bytes)} to download.` : "Nothing to download."}
  </p>
  <div class="changes">
    {#if changes.commits.length}
      <ul class="commits">
        {#each changes.commits.slice(0, MAX_COMMITS) as commit (commit.sha)}
          <li>{commit.title || commit.sha.slice(0, 7)} <span class="when">{format.ago(commit.date)}</span></li>
        {/each}
        {#if changes.commits.length > MAX_COMMITS}<li>and {changes.commits.length - MAX_COMMITS} more</li>{/if}
      </ul>
    {/if}
    {@render group("changed", changes.changed)}
    {@render group("new", changes.added)}
    {@render group("removed", changes.removed)}
    {#if !changes.known}
      <div class="hint">This model was saved by an older Hoard, so it can't tell which files changed.</div>
    {:else if !losesFiles && !changes.added.length}
      <div class="hint">None of the files you saved changed.</div>
    {/if}
  </div>
  {#if losesFiles}
    <label class="file-row keep">
      <input type="checkbox" bind:checked={keep}>
      <span class="path">
        Keep the version I have now{#if keptBytes}{" "}(takes {format.bytes(keptBytes)}){/if}
        <span class="when">{keep ? "You can go back to it any time." : "It will be replaced for good."}</span>
      </span>
    </label>
  {/if}
{/if}
<div class="actions">
  <button class="btn" data-focus onclick={() => { ui.updating = null; }}>Never mind</button>
  <button class="btn primary" disabled={!changes || starting} onclick={update}><Icon name="down" />Update now</button>
</div>

{#snippet group(label: string, list: Change[])}
  {#each list as change (change.path)}
    <div class="change">
      <span class={["tag", label === "removed" && "danger", label === "new" && "ok"]}>{label}</span>
      <span class="path mono">{change.path}</span>
      <span class="size">{size(change)}</span>
    </div>
  {/each}
{/snippet}
