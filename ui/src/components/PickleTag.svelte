<script lang="ts">
  const HINT =
    "Has .bin/.pt/.pth files. These use Python pickle, which can run code when loaded with torch.load(). " +
    "Prefer safetensors, or load with weights_only=True.";
</script>

<span class="tag warn" title={HINT}>pickle</span>
