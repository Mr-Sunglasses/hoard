<!-- Pick which files of a repo to download. -->
<script lang="ts">
  import { untrack } from "svelte";
  import { SvelteSet } from "svelte/reactivity";
  import Icon from "../components/Icon.svelte";
  import Notice from "../components/Notice.svelte";
  import PickleTag from "../components/PickleTag.svelte";
  import * as format from "../lib/format.ts";
  import {
    DEFAULT_QUANT, defaultSelection, isGguf, isSafetensors, isWeight, presets, quantizations, type Keep,
  } from "../lib/models.ts";
  import type { FileEntry, Repo } from "../lib/types.ts";
  import { downloads } from "../state/downloads.svelte.ts";
  import { library } from "../state/library.svelte.ts";
  import { token } from "../state/token.svelte.ts";
  import { ui } from "../state/ui.svelte.ts";

  const MAX_QUANT_CHIPS = 8;

  interface Props {
    repo: Repo;
    branch: string;
    /** "" is the newest of the branch. */
    commit: string;
    /** Look at the version the model is pinned to instead. */
    showPinned: () => void;
  }
  let { repo, branch, commit, showPinned }: Props = $props();

  const paths = $derived(repo.files.map((f) => f.path));
  const weights = $derived(repo.files.filter((f) => isWeight(f.path)));
  const others = $derived(repo.files.filter((f) => !isWeight(f.path)));
  const quants = $derived(quantizations(paths));
  const ggufCount = $derived(paths.filter(isGguf).length);
  const mixedFormats = $derived(paths.some(isSafetensors) && weights.some((f) => !isSafetensors(f.path)));
  const flagged = $derived(repo.security.issues);
  const hasToken = $derived(!!token.current?.source && token.current.valid !== false);

  const chips = $derived.by(() => {
    const list: { id: string; label: string; keep: Keep }[] = [{ id: "all", label: "everything", keep: presets.all() }];
    if (paths.some(isSafetensors)) {
      list.push({ id: "safetensors", label: "safetensors + configs", keep: presets.safetensors() });
    }
    if (quants.length > 1) {
      list.push(...quants.slice(0, MAX_QUANT_CHIPS).map((q) => ({ id: `quant:${q}`, label: q, keep: presets.quant(q) })));
    }
    return [...list, { id: "configsOnly", label: "configs only", keep: presets.configsOnly() }];
  });

  const start = untrack(() => defaultSelection(paths));
  let preset = $state(start.preset);
  let pattern = $state("");
  let starting = $state(false);
  let keep = $state(library.keepsVersions);
  const selected = new SvelteSet<string>(untrack(() => paths.filter(start.keep)));

  const chosen = $derived(repo.files.filter((f) => selected.has(f.path)));
  // The model card and license come along anyway.
  const nothingChosen = $derived(chosen.every((f) => f.always_saved) && !repo.files.every((f) => f.always_saved));
  const size = $derived(sum(chosen));
  // Hoard keeps some space free on the disk (MIN_FREE_GB on the server).
  const usable = $derived(library.disk && Math.max(0, library.disk.free - library.disk.reserve));
  const tooBig = $derived(usable !== null && size > usable);

  /** Another version of this model is on the shelf, and makes way for this one. */
  const replaces = $derived(repo.in_library && repo.local_sha !== null && repo.local_sha !== repo.sha);
  /** Only a version someone picked replaces a pinned one. */
  const heldBack = $derived(replaces && repo.local_pinned && !commit);

  function sum(files: FileEntry[]) {
    return files.reduce((total, f) => total + f.size, 0);
  }

  /** Tick exactly the files the rule keeps, and highlight a chip. */
  function select(newPreset: string, keep: Keep) {
    preset = newPreset;
    selected.clear();
    for (const path of paths.filter(keep)) selected.add(path);
  }

  function onpattern() {
    if (pattern.trim()) select("", presets.pattern(pattern.trim()));
  }

  function toggle(path: string) {
    if (!selected.delete(path)) selected.add(path);
    preset = "";
  }

  async function download() {
    starting = true;
    await ui.attempt(async () => {
      await downloads.start(repo.id, chosen.length === paths.length ? null : chosen.map((f) => f.path), {
        revision: branch,
        commit: commit || undefined,
        keep: replaces ? keep : undefined,
      });
      ui.toast(`Downloading ${repo.id}`);
      ui.panel = null;
    });
    starting = false;
  }
</script>

<div class="panel-body">
  {#if flagged.length}
    <Notice kind="danger" icon="alert">
      <b>Hugging Face's security scan flagged {flagged.length === 1 ? "a file" : `${flagged.length} files`}:</b>
      <ul class="problems">
        {#each flagged as { path, level } (path)}<li><span class="mono">{path}</span> ({level || "issue"})</li>{/each}
      </ul>
      Leave {flagged.length === 1 ? "it" : "them"} unticked unless you trust this repo.
    </Notice>
  {/if}

  {#if repo.gated}
    <Notice kind="note" icon="lock">
      <b>Gated model.</b> Accept its terms on
      <a href="https://huggingface.co/{repo.id}" target="_blank" rel="noopener">its Hugging Face page</a> first.
      {#if hasToken}
        Your token{token.current?.user ? ` (${token.current.user})` : ""} will be used.
      {:else}
        You also need a Hugging Face token.<br>
        <button class="btn sm" onclick={() => { ui.settingsOpen = true; }}><Icon name="key" />Add token</button>
      {/if}
    </Notice>
  {/if}

  {#if heldBack}
    <Notice kind="note" icon="pin">
      <b>Pinned to version {repo.local_sha!.slice(0, 7)}.</b> Unpin it in the library to get this newer one, or add
      files to the version you have.<br>
      <button class="btn sm" onclick={showPinned}>Show {repo.local_sha!.slice(0, 7)}</button>
    </Notice>
  {:else if replaces}
    <Notice kind="info" icon="retry">
      You have version <b>{repo.local_sha!.slice(0, 7)}</b> of this model. This one, <b>{repo.sha.slice(0, 7)}</b>, takes
      its place.
      {#if repo.local_pinned}
        The one you have is pinned, so it's kept as an old version.
      {:else}
        <label class="keep"><input type="checkbox" bind:checked={keep}>Keep the version I have now</label>
      {/if}
    </Notice>
  {:else if repo.in_library}
    <Notice kind="ok" icon="check">Already on your shelf. Ticked files that are missing will be added.</Notice>
  {/if}

  {#if commit}
    <Notice kind="info" icon="pin">
      The version you picked will be pinned: Hoard stays there until you unpin it in the library.
    </Notice>
  {/if}

  {#if ggufCount > 1}
    <Notice kind="info" icon="cube">
      {ggufCount} GGUF files here, one per quantization.
      {#if quants.includes(DEFAULT_QUANT)}
        <b>{DEFAULT_QUANT}</b> is ticked: a good balance of size and quality. Bigger (Q5, Q6, Q8) stays closer to the
        original; smaller (Q3, Q2) loses more.
      {:else}
        Pick the quantization you want.
      {/if}
    </Notice>
  {:else if mixedFormats}
    <Notice kind="info" icon="cube">
      Same weights in several formats here. Only <b>safetensors</b> is ticked to save space.
    </Notice>
  {/if}

  {#if chosen.some((f) => f.pickle)}
    <Notice kind="note" icon="alert">
      <b>Some ticked files use pickle</b> (.bin, .pt, .pth). Loading them with <span class="mono">torch.load()</span>
      can run code hidden in the file. Prefer safetensors, or load with <span class="mono">weights_only=True</span>.
    </Notice>
  {/if}

  <div class="presets">
    {#each chips as { id, label, keep } (id)}
      <button class={["chip", preset === id && "on"]} aria-pressed={preset === id}
              onclick={() => { pattern = ""; select(id, keep); }}>{label}</button>
    {/each}
  </div>
  <label class="field sk thin pattern">
    <Icon name="search" />
    <input type="text" placeholder="tick weights matching a pattern, e.g. *Q5_K_M*" aria-label="Pattern"
           bind:value={pattern} oninput={onpattern}>
  </label>

  {@render group("Weights", weights)}
  {@render group("Configs & the rest", others)}
</div>

<div class="panel-foot">
  <div class="selection">
    <div class="total">{format.bytes(size)}</div>
    <div class={["detail", tooBig && "too-big"]}>
      {#if tooBig}
        won't fit: only {format.bytes(usable!)} usable
      {:else}
        {chosen.length} of {paths.length} files{usable === null ? "" : ` · ${format.bytes(usable)} usable`}
      {/if}
    </div>
  </div>
  <button class="btn primary" disabled={nothingChosen || tooBig || starting || heldBack} onclick={download}>
    <Icon name="down" />Add to hoard
  </button>
</div>

{#snippet group(title: string, files: FileEntry[])}
  {#if files.length}
    <div class="group-head">
      <span class="title">{title}</span>
      <span class="total">{files.length} files · {format.bytes(sum(files))}</span>
    </div>
    {#each files as file (file.path)}
      <label class={["file-row", isWeight(file.path) && "weight"]}>
        <input type="checkbox" disabled={file.always_saved} bind:checked={() => selected.has(file.path), () => toggle(file.path)}>
        <Icon name={isWeight(file.path) ? "cube" : "file"} />
        <span class="path mono">{file.path}</span>
        {#if file.always_saved}
          <span class="tag" title="So you can tell later what this model is, and what you may do with it">always saved</span>
        {/if}
        {#if file.pickle}<PickleTag />{/if}
        {#if flagged.some((f) => f.path === file.path)}<span class="tag danger">flagged</span>{/if}
        <span class="size">{format.bytes(file.size)}</span>
      </label>
    {/each}
  {/if}
{/snippet}
