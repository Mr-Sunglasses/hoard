<!-- Under a model's files: the versions that updates replaced. -->
<script lang="ts">
  import Icon from "../components/Icon.svelte";
  import { errorText } from "../lib/api.ts";
  import * as format from "../lib/format.ts";
  import type { Model, Version } from "../lib/types.ts";
  import { library } from "../state/library.svelte.ts";
  import { ui } from "../state/ui.svelte.ts";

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

  const short = (version: Version) => version.sha.slice(0, 7);

  async function change(action: () => Promise<unknown>, done: string) {
    busy = true;
    await ui.attempt(async () => {
      await action();
      ui.toast(done);
    });
    busy = false;
  }

  async function restore(version: Version) {
    const confirmed = await ui.ask({
      title: "Go back to this version?",
      subject: `${model.repo_id} at ${short(version)}`,
      message: model.incomplete
        ? "becomes the current version again. The unfinished update is dropped."
        : "becomes the current version again. The one you have now is kept as an old version.",
      confirmLabel: "Bring it back",
      safe: true,
    });
    if (confirmed) await change(() => library.restoreVersion(model.name, version.sha), `${model.repo_id} is back at ${short(version)}`);
  }

  async function remove(version: Version) {
    const confirmed = await ui.ask({
      title: "Throw this version out?",
      subject: `${model.repo_id} at ${short(version)}`,
      message: `will be deleted for good. That frees ${format.bytes(version.own_bytes)}.`,
      confirmLabel: "Delete it",
    });
    if (confirmed) await change(() => library.deleteVersion(model.name, version.sha), `Deleted version ${short(version)}`);
  }
</script>

<div class="versions">
  <div class="group-head"><span class="title">Old versions</span></div>
  {#if error}<div class="hint">{error}</div>{/if}
  {#each versions as version (version.sha)}
    <div class="version">
      <div class="about">
        <span class="mono" title={version.path}>{short(version)}</span>
        {#if version.incomplete}<span class="tag" title="Some of its files were never downloaded">unfinished</span>{/if}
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
    </div>
  {/each}
</div>
