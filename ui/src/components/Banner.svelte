<!-- Warnings under the top bar: server setup problems, and a missing password. -->
<script lang="ts">
  import { storage } from "../lib/api.ts";
  import { library } from "../state/library.svelte.ts";
  import { token } from "../state/token.svelte.ts";
  import Notice from "./Notice.svelte";

  const HIDE_KEY = "hide-no-password-warning";

  let hidden = $state(storage.get(HIDE_KEY) !== null);
  const noPassword = $derived(token.current?.protected === false && !hidden);

  function hide() {
    storage.set(HIDE_KEY, "1");
    hidden = true;
  }
</script>

{#if library.problems.length || noPassword}
  <div class="banner">
    {#each library.problems as problem (problem)}
      <Notice kind="danger" icon="alert"><b>Setup problem.</b> {problem}</Notice>
    {/each}
    {#if noPassword}
      <Notice kind="note" icon="lock">
        <b>No password set.</b> Anyone on your network can use Hoard{token.current?.source ? ", including your Hugging Face token" : ""}.
        Set <span class="mono">APP_PASSWORD</span> on the server to lock it.
        <button class="btn sm ghost" onclick={hide}>Hide</button>
      </Notice>
    {/if}
  </div>
{/if}
