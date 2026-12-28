<script lang="ts">
  let { message }: { message: string } = $props();
</script>

<div class="error-box sk thin" role="alert">{message}</div>
