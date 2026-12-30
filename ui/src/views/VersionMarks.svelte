<!-- What someone said about a version: its note and its pin, and the buttons to change them. -->
<script lang="ts">
  import Icon from "../components/Icon.svelte";
  import { library } from "../state/library.svelte.ts";
  import { ui } from "../state/ui.svelte.ts";

  interface Props {
    /** The model's folder. */
    name: string;
    sha: string;
    pinned: boolean;
    note: string | null;
    disabled: boolean;
  }
  let { name, sha, pinned, note, disabled }: Props = $props();

  const NOTE_LENGTH = 200; // the server's limit
  const short = $derived(sha.slice(0, 7));

  let draft = $state<string | null>(null);
  let busy = $state(false);

  async function save(what: { pinned?: boolean; note?: string }, done: string) {
    busy = true;
    await ui.attempt(async () => {
      await library.annotate(name, sha, what);
      draft = null;
      ui.toast(done);
    });
    busy = false;
  }

  const togglePin = () =>
    save({ pinned: !pinned }, pinned ? `Unpinned ${short}` : `Pinned ${short}: Hoard won't replace or delete it by itself`);

  function saveNote(event: SubmitEvent) {
    event.preventDefault();
    void save({ note: draft ?? "" }, draft?.trim() ? "Note saved" : "Note removed");
  }

  /** Escape leaves the note alone, not the whole page. */
  function onkeydown(event: KeyboardEvent) {
    if (event.key !== "Escape") return;
    event.stopPropagation();
    draft = null;
  }
</script>

<button class="btn sm ghost icon" title={note ? "Change the note" : "Write a note"} disabled={busy || disabled}
        onclick={() => { draft = draft === null ? note ?? "" : null; }}><Icon name="pencil" /></button>
<button class={["btn sm ghost icon", pinned && "on"]} aria-pressed={pinned} disabled={busy || disabled}
        title={pinned ? "Unpin this version" : "Pin this version, so it always stays"}
        onclick={togglePin}><Icon name="pin" /></button>
{#if draft !== null}
  <form class="note-form" onsubmit={saveNote}>
    <label class="field sk thin">
      <!-- svelte-ignore a11y_autofocus -->
      <input type="text" aria-label="Note" placeholder="e.g. works with my LoRA" maxlength={NOTE_LENGTH} autofocus
             bind:value={draft} {onkeydown}>
    </label>
    <button class="btn sm primary" disabled={busy}>Save note</button>
  </form>
{:else if note}
  <div class="version-note">{note}</div>
{/if}
