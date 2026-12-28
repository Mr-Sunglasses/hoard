<!-- Library tab: stats, and the list of saved models. -->
<script lang="ts">
  import EmptyState from "../components/EmptyState.svelte";
  import ErrorBox from "../components/ErrorBox.svelte";
  import Icon from "../components/Icon.svelte";
  import Loading from "../components/Loading.svelte";
  import type { Model } from "../lib/types.ts";
  import { library } from "../state/library.svelte.ts";
  import { ui } from "../state/ui.svelte.ts";
  import LibraryRow from "./LibraryRow.svelte";
  import LibraryStats from "./LibraryStats.svelte";

  const SORTS = {
    recent: (a: Model, b: Model) => (b.downloaded_at ?? "").localeCompare(a.downloaded_at ?? ""),
    name: (a: Model, b: Model) => a.repo_id.localeCompare(b.repo_id),
    size: (a: Model, b: Model) => b.size - a.size,
  };

  let filter = $state("");
  let format = $state("");
  let sort = $state<keyof typeof SORTS>("recent");
  let checkingAll = $state(false);

  const formats = $derived([...new Set(library.models.flatMap((m) => m.formats))].sort());
  const shown = $derived(
    library.models
      .filter((m) => m.repo_id.toLowerCase().includes(filter.trim().toLowerCase()))
      .filter((m) => !format || m.formats.includes(format))
      .sort(SORTS[sort]),
  );

  // The last model with the chosen format was deleted.
  $effect(() => { if (format && !formats.includes(format)) format = ""; });

  async function checkAll() {
    checkingAll = true;
    const { available, gone, failed } = await library.checkAll();
    checkingAll = false;
    if (gone) ui.toast(`${gone} model${gone > 1 ? "s are" : " is"} no longer on Hugging Face. Your copy is safe.`);
    if (available) ui.toast(`${available} update${available > 1 ? "s" : ""} available`);
    else if (failed) ui.toast(`Couldn't check ${failed} model${failed > 1 ? "s" : ""}`, true);
    else if (!gone) ui.toast("Everything is up to date");
  }
</script>

<LibraryStats />

<div class="toolbar">
  <label class="field sk thin">
    <Icon name="search" />
    <input type="text" placeholder="Filter your models…" aria-label="Filter your models" data-search bind:value={filter}>
  </label>
  <span class="select sk thin">
    <select aria-label="Format" bind:value={format}>
      <option value="">All formats</option>
      {#each formats as name (name)}<option value={name}>{name}</option>{/each}
    </select>
  </span>
  <span class="select sk thin">
    <select aria-label="Sort by" bind:value={sort}>
      <option value="recent">Recently saved</option>
      <option value="name">Name</option>
      <option value="size">Biggest first</option>
    </select>
  </span>
  <button class="btn" title="Check for updates" disabled={checkingAll} onclick={checkAll}>
    <Icon name="refresh" /><span class="wide-only">Check for updates</span>
  </button>
</div>

{#if library.error}
  <ErrorBox message={library.error} />
{:else if !library.loaded}
  <Loading text="opening the hoard" />
{:else if !library.models.length}
  <EmptyState doodle="box" title="The shelf is empty" text="Find a model on Hugging Face and save it here."
              action={{ tab: "browse", label: "Browse models", primary: true }} />
{:else if !shown.length}
  <EmptyState doodle="search" title="Nothing matches" text="No saved model matches this filter." />
{:else}
  <div class="list sk">
    {#each shown as model (model.name)}<LibraryRow {model} />{/each}
  </div>
{/if}
