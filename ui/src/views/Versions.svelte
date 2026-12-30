<!-- Under a model's files: the version in use, and the ones that updates replaced. -->
<script lang="ts">
  import Icon from "../components/Icon.svelte";
  import { errorText } from "../lib/api.ts";
  import * as format from "../lib/format.ts";
  import type { Model, Version } from "../lib/types.ts";
  import { library } from "../state/library.svelte.ts";
  import { ui } from "../state/ui.svelte.ts";
  import VersionMarks from "./VersionMarks.svelte";

  let { model }: { model: Model } = $props();

  let versions = $state.raw<Version[]>([]);
  let error = $state("");
  let busy = $state(false);

  // Read again whenever the library was reloaded.
  $effect(() => {
    let outdated = false;
    library.versions(model.name).then(
      (list) => { if (!outdated) { versions = list; error = ""; } },
      (e) => { if (!outdated) error = errorText(e); },
    );
    return () => { outdated = true; };
  });

  const short = (version: { sha: string }) => version.sha.slice(0, 7);

  async function change(action: () => Promise<unknown>, done: string) {
    busy = true;
    await ui.attempt(async () => {
      await action();
      ui.toast(done);
    });
    busy = false;
  }

  const setAutoUpdate = (on: boolean) => change(
    () => library.setAutoUpdate(model.name, on),
    on ? `${model.repo_id} updates by itself from now on` : `${model.repo_id} waits for you to update it`,
  );

  async function restore(version: Version) {
    const confirmed = await ui.ask({
      title: "Go back to this version?",
      subject: `${model.repo_id} at ${short(version)}`,
      message: model.incomplete
        ? "becomes the current version again. The unfinished update is dropped."
        : "becomes the current version again. The one you have now is kept as an old version."
          + (version.pinned ? "" : " Pin it afterwards if you want to stay there."),
      confirmLabel: "Bring it back",
      safe: true,
    });
    if (confirmed) await change(() => library.restoreVersion(model.name, version.sha), `${model.repo_id} is back at ${short(version)}`);
  }

  async function remove(version: Version) {
    const confirmed = await ui.ask({
      title: "Throw this version out?",
      subject: `${model.repo_id} at ${short(version)}`,
      message: `${version.pinned ? "is pinned. It " : ""}will be deleted for good. That frees ${format.bytes(version.own_bytes)}.`,
      confirmLabel: "Delete it",
    });
    if (confirmed) await change(() => library.deleteVersion(model.name, version.sha), `Deleted version ${short(version)}`);
  }
</script>

<div class="versions">
  {#if model.sha}
    <div class="group-head"><span class="title">This version</span></div>
    <div class="current-version">
      <div class="about">
        <span class="mono" title={model.sha}>{model.sha.slice(0, 7)}</span>
        <span class="hint">
          {#if model.pinned}pinned, so it stays until you unpin it{:else}follows {model.revision || "main"}{/if}
        </span>
      </div>
      <VersionMarks name={model.name} sha={model.sha} pinned={!!model.pinned} note={model.note ?? null}
                    disabled={model.downloading} />
    </div>
    {#if !model.pinned}
      <label class="file-row auto-update">
        <input type="checkbox" checked={!!model.auto_update} disabled={busy || model.downloading || !library.checksDaily}
               onchange={(event) => setAutoUpdate(event.currentTarget.checked)}>
        <span>
          Update by itself
          <span class="hint">
            {#if !library.checksDaily}Hoard doesn't look for updates, because CHECK_EVERY_HOURS is 0
            {:else if library.keepsVersions}old versions are kept, so this can take more and more space
            {:else}new versions replace the old one{/if}
          </span>
        </span>
      </label>
    {/if}
  {/if}
  {#if versions.length}<div class="group-head"><span class="title">Old versions</span></div>{/if}
  {#if error}<div class="hint">{error}</div>{/if}
  {#each versions as version (version.sha)}
    <div class="version">
      <div class="about">
        <span class="mono" title={version.path}>{short(version)}</span>
        {#if version.incomplete}<span class="tag" title="Some of its files were never downloaded">unfinished</span>{/if}
        {#if version.pinned}<span class="tag blue" title="Hoard won't delete it by itself"><Icon name="pin" />pinned</span>{/if}
        <span class="hint">
          {format.bytes(version.size)} · {version.file_count} files
          {#if version.downloaded_at}· saved {format.ago(version.downloaded_at)}{/if}
          · deleting it frees {format.bytes(version.own_bytes)}
        </span>
      </div>
      <button class="btn sm" disabled={busy || model.downloading} onclick={() => restore(version)}>
        <Icon name="retry" />Go back to this
      </button>
      <button class="btn sm ghost icon danger" title="Delete this version" disabled={busy || model.downloading}
              onclick={() => remove(version)}><Icon name="trash" /></button>
      <VersionMarks name={model.name} sha={version.sha} pinned={version.pinned} note={version.note}
                    disabled={busy || model.downloading} />
    </div>
  {/each}
</div>
