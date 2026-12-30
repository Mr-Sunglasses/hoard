<!-- Everything above the page: the model panel, dialogs and toasts.
     They share one backdrop; a dialog can open on top of the panel. -->
<script lang="ts">
  import { cubicOut } from "svelte/easing";
  import { prefersReducedMotion } from "svelte/motion";
  import type { Attachment } from "svelte/attachments";
  import { ui } from "../state/ui.svelte.ts";
  import ConfirmDialog from "../views/ConfirmDialog.svelte";
  import ModelPanel from "../views/ModelPanel.svelte";
  import Settings from "../views/Settings.svelte";
  import UpdateDialog from "../views/UpdateDialog.svelte";
  import Icon from "./Icon.svelte";

  const time = (ms: number) => (prefersReducedMotion.current ? 0 : ms);

  const fade = (_: Element) => ({ duration: time(200), css: (t: number) => `opacity: ${t}` });
  const slide = (_: Element) => ({
    duration: time(250),
    easing: cubicOut,
    css: (_t: number, u: number) => `transform: translateX(${u * 104}%)`,
  });
  const settle = (_: Element) => ({
    duration: time(180),
    easing: cubicOut,
    css: (t: number, u: number) =>
      `opacity: ${t}; transform: translate(-50%, ${u * 4 - 50}%) rotate(${u * -0.6 - 0.4}deg)`,
  });

  /** Move the keyboard into an overlay, and back to where it was afterwards. */
  const holdFocus: Attachment<HTMLElement> = (overlay) => {
    const before = document.activeElement;
    (overlay.querySelector<HTMLElement>("[data-focus]") ?? overlay).focus();
    return () => {
      const now = document.activeElement;
      const lost = !now || now === document.body || overlay.contains(now);
      // Only once the page can be focused again.
      if (lost && before instanceof HTMLElement) requestAnimationFrame(() => before.focus());
    };
  };
</script>

<svelte:window onkeydown={(event) => { if (event.key === "Escape") ui.closeTopmost(); }} />

{#if ui.panel || ui.modalOpen}
  <!-- Keyboard users have Escape and the close buttons. -->
  <div class="backdrop" role="presentation" transition:fade onclick={() => ui.closeTopmost()}></div>
{/if}

{#if ui.panel}
  <div class="drawer" role="dialog" aria-modal="true" aria-label={ui.panel} tabindex="-1" inert={ui.modalOpen}
       transition:slide {@attach holdFocus}>
    {#key ui.panel}<ModelPanel repoId={ui.panel} />{/key}
  </div>
{/if}

{#if ui.settingsOpen}
  <div class="modal wide sk" role="dialog" aria-modal="true" aria-label="Hugging Face token" tabindex="-1"
       transition:settle {@attach holdFocus}>
    <span class="tape"></span>
    <Settings />
  </div>
{/if}

{#if ui.updating}
  <div class="modal wide sk" role="dialog" aria-modal="true" aria-label="Update {ui.updating.repo_id}" tabindex="-1"
       transition:settle {@attach holdFocus}>
    <span class="tape"></span>
    <UpdateDialog model={ui.updating} />
  </div>
{/if}

{#if ui.question}
  <div class="modal sk" role="alertdialog" aria-modal="true" aria-label={ui.question.title} tabindex="-1"
       transition:settle {@attach holdFocus}>
    <span class="tape"></span>
    <ConfirmDialog question={ui.question} />
  </div>
{/if}

<div class="toasts" role="status">
  {#each ui.toasts as toast (toast.id)}
    <div class={["toast", toast.isError && "error"]}>
      <Icon name={toast.isError ? "alert" : "check"} /><span>{toast.message}</span>
    </div>
  {/each}
</div>
