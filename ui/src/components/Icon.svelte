<!-- A hand-drawn icon from public/icons.svg. -->
<script module lang="ts">
  export type IconName =
    | "cube" | "search" | "down" | "trash" | "refresh" | "ext" | "x" | "chev" | "file" | "sun" | "moon"
    | "alert" | "check" | "lock" | "heart" | "retry" | "sliders" | "key" | "eye" | "pin" | "pencil";
</script>

<script lang="ts">
  let { name }: { name: IconName } = $props();
</script>

<svg class={["i", name === "chev" && "chev"]} aria-hidden="true"><use href="/static/icons.svg#i-{name}" /></svg>
