<!-- "note" is a sticky note (warnings); the others are dashed pen outlines. -->
<script lang="ts">
  import type { Snippet } from "svelte";
  import Icon, { type IconName } from "./Icon.svelte";

  interface Props {
    kind: "note" | "info" | "ok" | "danger";
    icon: IconName;
    children: Snippet;
  }
  let { kind, icon, children }: Props = $props();
</script>

<div class={["notice", kind, kind !== "note" && "sk thin"]}>
  <Icon name={icon} />
  <div>{@render children()}</div>
</div>
