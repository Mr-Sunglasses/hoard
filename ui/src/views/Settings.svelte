<!-- Settings dialog: the Hugging Face token. -->
<script lang="ts">
  import Avatar from "../components/Avatar.svelte";
  import Icon from "../components/Icon.svelte";
  import Loading from "../components/Loading.svelte";
  import Notice from "../components/Notice.svelte";
  import { token } from "../state/token.svelte.ts";
  import { ui } from "../state/ui.svelte.ts";

  let input = $state("");
  let field = $state<HTMLInputElement>();
  let visible = $state(false);
  let busy = $state(false);
  let loading = $state(true);

  const current = $derived(token.current);
  const role = $derived(current?.role === "fineGrained" ? "fine-grained" : current?.role || "unknown");

  $effect(() => { void token.load().then(() => { loading = false; }); });
  $effect(() => field?.focus());

  async function save(event: SubmitEvent) {
    event.preventDefault();
    if (!input.trim()) {
      field?.focus();
      ui.toast("Paste a token first", true);
      return;
    }
    busy = true;
    await ui.attempt(async () => {
      const user = await token.save(input.trim());
      input = "";
      ui.toast(`Token saved, signed in as ${user}`);
    });
    busy = false;
  }

  const remove = () => ui.attempt(async () => {
    await token.remove();
    ui.toast("Token removed");
  });
</script>

<button class="btn ghost icon close" title="Close" onclick={() => { ui.settingsOpen = false; }}><Icon name="x" /></button>
<h3>Hugging Face token</h3>

{#if loading}
  <Loading text="checking" boxed={false} />
{:else}
  {@render status()}
  {#if current?.ui_writable === false}
    <Notice kind="info" icon="lock">
      This token comes from the <span class="mono">HF_TOKEN</span> setting on the server, so it can't be changed here.
      Remove it from the server config to manage it from this page.
    </Notice>
  {:else}
    <form onsubmit={save}>
      <label class="field sk thin token-field">
        <Icon name="key" />
        <input type={visible ? "text" : "password"} placeholder={current?.source ? "paste a new token to replace it" : "hf_…"}
               aria-label="Token" autocomplete="off" autocapitalize="off" spellcheck="false"
               bind:this={field} bind:value={input}>
        <button type="button" class="btn ghost sm icon" title="Show / hide" onclick={() => { visible = !visible; }}>
          <Icon name="eye" />
        </button>
      </label>
      <div class="actions">
        {#if current?.source === "ui"}
          <button type="button" class="btn danger" onclick={remove}><Icon name="trash" />Remove</button>
        {/if}
        <button class="btn primary" disabled={busy}><Icon name="check" />{busy ? "Checking…" : "Check & save"}</button>
      </div>
    </form>
  {/if}
  <ul class="fine-print">
    <li>
      Make one at <a href="https://huggingface.co/settings/tokens" target="_blank" rel="noopener">huggingface.co/settings/tokens</a>.
      The <b>Read</b> type is enough.
    </li>
    <li>
      It's checked with Hugging Face, then kept only on the server (an owner-only file in <span class="mono">/config</span>).
      It's never sent back to the browser.
    </li>
    {#if current?.protected === false}
      <li class="warn">
        This page has no password, so anyone on your network could download using the saved token.
        Set <span class="mono">APP_PASSWORD</span> on the server to lock it.
      </li>
    {/if}
  </ul>
{/if}

{#snippet status()}
  {#if !current}
    <Notice kind="danger" icon="alert">Couldn't ask the server about the token. Is it running?</Notice>
  {:else if !current.source}
    <div class="token-status sk thin">
      <Icon name="key" />
      <div>
        <div class="who">No token yet</div>
        <div class="meta">Public models download fine. Gated ones (Llama, Gemma…) need a token.</div>
      </div>
    </div>
  {:else if current.valid === false}
    <Notice kind="note" icon="alert">
      <b>Hugging Face rejected the saved token</b> ({current.hint}). It may have been revoked; replace it below.
    </Notice>
  {:else if !current.valid}
    <Notice kind="info" icon="alert"><b>Couldn't check the saved token</b> ({current.hint}). {current.error}</Notice>
  {:else}
    <div class="token-status sk thin">
      <Avatar repoId={current.user || "?"} />
      <div>
        <div class="who">Signed in as {current.user}</div>
        <div class="meta">
          <span class="mono">{current.hint}</span> · {current.token_name ? `${current.token_name} · ` : ""}{role} access ·
          {current.source === "env" ? "from HF_TOKEN on the server" : "saved on the server"}
        </div>
      </div>
    </div>
    {#if current.role && current.role !== "read"}
      <Notice kind="info" icon="alert">
        This token has <b>{role}</b> access. Hoard only reads, so a <b>Read</b> token is the safer choice.
      </Notice>
    {/if}
  {/if}
{/snippet}
