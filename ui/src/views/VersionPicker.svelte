<!-- In the model panel: which branch and commit of the repo to look at, and download. -->
<script lang="ts">
  import Icon from "../components/Icon.svelte";
  import { api, errorText, withQuery } from "../lib/api.ts";
  import * as format from "../lib/format.ts";
  import type { History } from "../lib/types.ts";

  interface Props {
    repoId: string;
    /** The branch or tag. */
    branch: string;
    /** "" is the newest. */
    commit: string;
    /** The commit that's shown now. */
    sha: string | undefined;
  }
  let { repoId, branch = $bindable(), commit = $bindable(), sha }: Props = $props();

  const TITLE_LENGTH = 50;

  // Most people want the newest version, so Hugging Face is only asked when someone opens this.
  let open = $state(false);
  let history = $state.raw<History | null>(null);
  let error = $state("");

  $effect(() => {
    if (!open) return;
    let outdated = false;
    api.get<History>(withQuery("/api/repo/history", { repo_id: repoId, revision: branch })).then(
      (found) => { if (!outdated) { history = found; error = ""; } },
      (e) => { if (!outdated) error = errorText(e); },
    );
    return () => { outdated = true; };
  });

  const older = $derived(history?.commits.slice(1) ?? []);
  const names = $derived(history ? [...history.refs.branches, ...history.refs.tags].map((ref) => ref.name) : []);

  const title = (text: string) => (text.length > TITLE_LENGTH ? `${text.slice(0, TITLE_LENGTH)}…` : text);
</script>

<div class="version-picker">
  {#if !open}
    <span>{commit ? "version" : "newest version"} <span class="mono">{sha?.slice(0, 7) ?? "…"}</span></span>
    <button class="btn sm ghost" onclick={() => { open = true; }}><Icon name="retry" />Other versions</button>
  {:else if error}
    <span class="error-text" title={error}>{error}</span>
  {:else if !history}
    <span>looking up the versions…</span>
  {:else}
    {#if names.length > 1}
      <span class="select sk thin">
        <select aria-label="Branch" bind:value={() => branch, (name) => { commit = ""; branch = name; }}>
          {#each new Set([branch, ...names]) as name (name)}<option value={name}>{name}</option>{/each}
        </select>
      </span>
    {/if}
    <span class="select sk thin commit">
      <select aria-label="Version" bind:value={commit}>
        <option value="">newest{history.commits[0] ? ` · ${format.ago(history.commits[0].date)}` : ""}</option>
        {#if commit && !older.some((c) => c.sha === commit)}<option value={commit}>{commit.slice(0, 7)}</option>{/if}
        {#each older as { sha, date, title: text } (sha)}
          <option value={sha}>{sha.slice(0, 7)} · {format.ago(date)} · {title(text)}</option>
        {/each}
      </select>
    </span>
  {/if}
</div>
