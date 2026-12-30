<!-- Model panel: repo facts, helpful notices, and the file picker. -->
<script lang="ts">
  import { untrack } from "svelte";
  import Avatar from "../components/Avatar.svelte";
  import ErrorBox from "../components/ErrorBox.svelte";
  import Icon from "../components/Icon.svelte";
  import Loading from "../components/Loading.svelte";
  import { api, errorText, withQuery } from "../lib/api.ts";
  import * as format from "../lib/format.ts";
  import type { Repo } from "../lib/types.ts";
  import { token } from "../state/token.svelte.ts";
  import { ui } from "../state/ui.svelte.ts";
  import FilePicker from "./FilePicker.svelte";
  import VersionPicker from "./VersionPicker.svelte";

  let { repoId }: { repoId: string } = $props();

  let repo = $state.raw<Repo | null>(null);
  let error = $state("");
  let branch = $state("main");
  /** "" is the newest of the branch. */
  let commit = $state("");

  const id = $derived(repo?.id ?? repoId);
  const [org, name] = $derived(format.splitRepoId(id));

  $effect(() => { if (!untrack(() => token.current)) void token.load(); });

  // The panel is made anew for every model, so this runs once per version someone looks at.
  $effect(() => {
    let outdated = false;
    repo = null;
    error = "";
    api.get<Repo>(withQuery("/api/repo", { repo_id: repoId, revision: commit || branch })).then(
      (found) => { if (!outdated) repo = found; },
      (e) => { if (!outdated) error = errorText(e); },
    );
    return () => { outdated = true; };
  });
</script>

<div class="panel-head">
  <div class="panel-title">
    <Avatar repoId={id} />
    <h3>{#if org}<span class="org">{org} /</span><br>{/if}{name}</h3>
    <a class="btn sm ghost icon" href="https://huggingface.co/{id}" target="_blank" rel="noopener"
       title="Open on Hugging Face"><Icon name="ext" /></a>
    <button class="btn sm ghost icon" title="Close" onclick={() => { ui.panel = null; }}><Icon name="x" /></button>
  </div>
  {#if repo}
    <div class="facts">
      {@render fact("task", format.taskName(repo.pipeline_tag) || "–")}
      {@render fact("license", repo.license || "–")}
      {@render fact("downloads", format.count(repo.downloads))}
      {@render fact("whole repo", format.bytes(repo.files.reduce((sum, f) => sum + f.size, 0)))}
    </div>
  {/if}
  <VersionPicker {repoId} bind:branch bind:commit sha={repo?.sha} />
</div>

{#if repo}
  <FilePicker {repo} {branch} {commit} showPinned={() => { commit = repo?.local_sha ?? ""; }} />
{:else}
  <div class="panel-body">
    {#if error}<ErrorBox message={error} />{:else}<Loading text="reading the file list" />{/if}
  </div>
{/if}

{#snippet fact(label: string, value: string)}
  <div class="fact sk"><div class="label">{label}</div><div class="value" title={value}>{value}</div></div>
{/snippet}
