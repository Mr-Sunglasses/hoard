<!-- Browse tab: search Hugging Face and open a model's panel. -->
<script lang="ts">
  import Avatar from "../components/Avatar.svelte";
  import EmptyState from "../components/EmptyState.svelte";
  import ErrorBox from "../components/ErrorBox.svelte";
  import Icon from "../components/Icon.svelte";
  import Loading from "../components/Loading.svelte";
  import RepoName from "../components/RepoName.svelte";
  import { api, errorText, withQuery } from "../lib/api.ts";
  import * as format from "../lib/format.ts";
  import type { SearchResult } from "../lib/types.ts";
  import { library } from "../state/library.svelte.ts";
  import { ui } from "../state/ui.svelte.ts";

  const TYPING_MS = 400;
  const LIMIT = 40;
  const REPO_ID = /^[\w.-]+\/[\w.-]+$/;
  const TASKS = [
    "text-generation", "image-text-to-text", "automatic-speech-recognition", "text-to-speech", "text-to-image",
    "feature-extraction", "sentence-similarity", "text-classification", "translation", "image-classification",
    "object-detection",
  ];
  const SORTS = {
    trending_score: "Trending",
    downloads: "Most downloaded",
    likes: "Most liked",
    last_modified: "Recently updated",
  };

  let query = $state("");
  let task = $state("");
  let sort = $state<keyof typeof SORTS>("trending_score");

  let results = $state.raw<SearchResult[] | null>(null);
  let caption = $state("");
  let error = $state("");
  /** A pasted repo id that search didn't find; it can still be opened. */
  let exactId = $state("");

  const saved = $derived(new Set(library.models.map((m) => m.repo_id)));

  let latestSearch = 0; // ignore answers that arrive after a newer search started
  let typing: ReturnType<typeof setTimeout> | undefined;

  $effect(() => { if (ui.tab === "browse" && !latestSearch) void search(); });

  async function search() {
    clearTimeout(typing);
    const id = ++latestSearch;
    const q = query.trim();
    const newCaption = (count: number) =>
      q ? `${count} result${count === 1 ? "" : "s"} for “${q}”`
        : `${SORTS[sort].toLowerCase()}${task ? ` · ${format.taskName(task).toLowerCase()}` : ""} on Hugging Face →`;
    results = null;
    error = caption = "";
    try {
      const found = await api.get<SearchResult[]>(withQuery("/api/search", { q, task, sort, limit: LIMIT }));
      if (id !== latestSearch) return;
      const missing = REPO_ID.test(q) && !found.some((r) => r.id.toLowerCase() === q.toLowerCase());
      exactId = missing ? q : "";
      results = missing ? [{ id: q }, ...found] : found;
      caption = newCaption(results.length);
    } catch (e) {
      if (id === latestSearch) error = errorText(e);
    }
  }

  function searchSoon() {
    clearTimeout(typing);
    typing = setTimeout(search, TYPING_MS);
  }

  function onsubmit(event: SubmitEvent) {
    event.preventDefault();
    void search();
  }
</script>

<form class="toolbar" {onsubmit}>
  <label class="field sk thin">
    <Icon name="search" />
    <input type="text" autocomplete="off" placeholder="Search models, or paste a repo id like Qwen/Qwen2.5-7B-Instruct"
           aria-label="Search models" data-search bind:value={query} oninput={searchSoon}>
  </label>
  <span class="select sk thin">
    <select aria-label="Task" bind:value={task} onchange={search}>
      <option value="">Any task</option>
      {#each TASKS as tag (tag)}<option value={tag}>{format.taskName(tag)}</option>{/each}
    </select>
  </span>
  <span class="select sk thin">
    <select aria-label="Sort by" bind:value={sort} onchange={search}>
      {#each Object.entries(SORTS) as [value, label] (value)}<option {value}>{label}</option>{/each}
    </select>
  </span>
</form>

<p class="caption">{caption}</p>

{#if error}
  <ErrorBox message={error} />
{:else if !results}
  <Loading text="asking Hugging Face" />
{:else if !results.length}
  <EmptyState doodle="search" title="No models found" text="Try different words or another task." />
{:else}
  <div class="list sk">
    {#each results as model (model.id)}
      <div class="item">
        <!-- The whole row is a big click target; the name is the real button, for the keyboard. -->
        <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
        <div class="row clickable" onclick={() => { ui.panel = model.id; }}>
          <Avatar repoId={model.id} />
          <div class="row-main">
            <button class="name"><RepoName repoId={model.id} /></button>
            <div class="sub">
              {#if saved.has(model.id)}<span class="tag ok"><Icon name="check" />on your shelf</span>{/if}
              {#if model.id === exactId}<span class="tag">open by repo id</span>{/if}
              {#if model.pipeline_tag}<span class="tag">{format.taskName(model.pipeline_tag)}</span>{/if}
              {#if model.library_name}<span class="wide-only">{model.library_name}</span>{/if}
              {#if model.last_modified}<span class="wide-only">updated {format.ago(model.last_modified)}</span>{/if}
            </div>
          </div>
          <div class="row-side sub result-stats">
            {#if model.downloads != null}
              <span class="counter" title="Downloads (last 30 days)"><Icon name="down" />{format.count(model.downloads)}</span>
            {/if}
            {#if model.likes != null}
              <span class="counter wide-only" title="Likes"><Icon name="heart" />{format.count(model.likes)}</span>
            {/if}
            <Icon name="chev" />
          </div>
        </div>
      </div>
    {/each}
  </div>
{/if}
