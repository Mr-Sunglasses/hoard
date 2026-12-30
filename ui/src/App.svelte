<script lang="ts">
  import Banner from "./components/Banner.svelte";
  import Icon from "./components/Icon.svelte";
  import Overlays from "./components/Overlays.svelte";
  import { downloads } from "./state/downloads.svelte.ts";
  import { library } from "./state/library.svelte.ts";
  import { token } from "./state/token.svelte.ts";
  import { TABS, ui } from "./state/ui.svelte.ts";
  import Browse from "./views/Browse.svelte";
  import Downloads from "./views/Downloads.svelte";
  import Library from "./views/Library.svelte";

  void token.load();
  $effect(() => downloads.watch());

  // The shelf is needed at once (Browse tags what you have), and refreshed whenever its tab opens.
  void library.load();
  let previousTab = ui.tab;
  $effect(() => {
    if (ui.tab === "library" && previousTab !== "library") void library.load();
    previousTab = ui.tab;
  });

  /** "/" jumps to the search or filter box of the current tab. */
  function onkeydown(event: KeyboardEvent) {
    const typing = /INPUT|SELECT|TEXTAREA/.test(document.activeElement?.tagName ?? "");
    if (event.key !== "/" || event.ctrlKey || event.metaKey || typing || ui.panel || ui.modalOpen) return;
    const box = document.querySelector<HTMLInputElement>("section:not([hidden]) [data-search]");
    if (!box) return;
    event.preventDefault();
    box.focus();
  }
</script>

<svelte:window {onkeydown} />

<div class="page" inert={ui.panel !== null || ui.modalOpen}>
  <header class="topbar">
    <div class="brand">
      <img class="brand-mark" src="/static/favicon.svg" alt="">
      <div class="brand-name">Hoard<small>your Hugging Face shelf</small></div>
    </div>

    <nav class="tabs">
      {#each TABS as tab (tab)}
        <button class={["tab", ui.tab === tab && "active"]} aria-current={ui.tab === tab ? "page" : undefined}
                onclick={() => ui.show(tab)}>
          {#if tab === "library"}Library
          {:else if tab === "browse"}Browse<span class="wide-only">&nbsp;Hugging Face</span>
          {:else}Downloads{#if downloads.activeCount}<span class="count">{downloads.activeCount}</span>{/if}{/if}
        </button>
      {/each}
    </nav>

    <div class="top-actions">
      <button class="btn ghost icon" title="Settings" onclick={() => { ui.settingsOpen = true; }}>
        <Icon name="sliders" />
      </button>
      <button class="btn ghost icon" title="Paper / chalkboard" onclick={() => ui.toggleTheme()}>
        <Icon name={ui.theme === "dark" ? "sun" : "moon"} />
      </button>
    </div>
  </header>

  <Banner />

  <!-- Hidden rather than removed, so searches, filters and open rows stay as they were. -->
  <main>
    <section hidden={ui.tab !== "library"}><Library /></section>
    <section hidden={ui.tab !== "browse"}><Browse /></section>
    <section hidden={ui.tab !== "downloads"}><Downloads /></section>
  </main>
</div>

<Overlays />
