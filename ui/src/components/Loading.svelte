<!-- Handwritten "loading..." with wiggling dots. -->
<script lang="ts">
  let { text, boxed = true }: { text: string; boxed?: boolean } = $props();
</script>

<div class={{ "list sk": boxed }} role="status">
  <div class="loading">{text}<span>.</span><span>.</span><span>.</span></div>
</div>
