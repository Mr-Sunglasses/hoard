<script lang="ts">
  import type { Question } from "../state/ui.svelte.ts";

  let { question }: { question: Question } = $props();
</script>

<h3>{question.title}</h3>
<p><b>{question.subject}</b> {question.message}</p>
<div class="actions">
  <button class="btn" data-focus onclick={() => question.answer(false)}>Never mind</button>
  <button class={["btn", question.safe ? "primary" : "danger-solid"]} onclick={() => question.answer(true)}>{question.confirmLabel}</button>
</div>
