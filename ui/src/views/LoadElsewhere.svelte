<!-- Under a model's files: the command that loads it on another computer (see src/mirror.rs). -->
<script lang="ts">
  import type { Model } from "../lib/types.ts";
  import { library } from "../state/library.svelte.ts";
  import { token } from "../state/token.svelte.ts";

  let { model }: { model: Model } = $props();

  const address = $derived(
    token.current?.protected ? `${location.protocol}//hoard:PASSWORD@${location.host}` : location.origin,
  );
  const revision = $derived(model.revision && model.revision !== "main" ? ` --revision ${model.revision}` : "");
</script>

<div class="elsewhere">
  <div class="hint">On another computer, get it from here instead of Hugging Face. transformers and llama.cpp follow <span class="mono">HF_ENDPOINT</span> too.
    {#if library.fetchesMissing}Files that aren't here yet are fetched and kept.{/if}</div>
  <code class="mono">HF_ENDPOINT={address} hf download {model.repo_id}{revision}</code>
</div>
