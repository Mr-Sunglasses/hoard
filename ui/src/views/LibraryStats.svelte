<!-- The three cards above the library: how many, how big, how much room is left. -->
<script lang="ts">
  import * as format from "../lib/format.ts";
  import { library } from "../state/library.svelte.ts";

  const models = $derived(library.models);
  const disk = $derived(library.disk);
  const modelBytes = $derived(models.reduce((sum, m) => sum + m.size + m.version_bytes, 0));
  const otherBytes = $derived(disk ? Math.max(0, disk.used - modelBytes) : 0);
  const biggest = $derived(models.length ? models.reduce((a, b) => (b.size > a.size ? b : a)) : null);

  const formatSummary = $derived.by(() => {
    const counts: Record<string, number> = {};
    for (const name of models.flatMap((m) => m.formats)) counts[name] = (counts[name] ?? 0) + 1;
    return Object.entries(counts).sort((a, b) => b[1] - a[1]).map(([name, n]) => `${n} ${name}`).join(" · ");
  });

  const percent = (bytes: number) => (disk ? `${(bytes / disk.total) * 100}%` : "0%");
</script>

<div class="stats">
  <div class="stat sk">
    <div class="stat-label">models on the shelf</div>
    <div class="stat-value">{disk ? models.length : "–"}</div>
    <div class="stat-sub">{disk ? formatSummary || "nothing saved yet" : "\u00a0"}</div>
  </div>
  <div class="stat sk">
    <div class="stat-label">space they take</div>
    <div class="stat-value">{disk ? format.bytes(modelBytes) : "–"}</div>
    <div class="stat-sub">
      {biggest ? `biggest: ${format.splitRepoId(biggest.repo_id)[1]} (${format.bytes(biggest.size)})` : "\u00a0"}
    </div>
  </div>
  <div class="stat sk">
    <div class="stat-label">free on disk</div>
    <div class="stat-value">{disk ? format.bytes(disk.free) : "–"}</div>
    <div class="stat-sub mono">{disk ? `${library.dir} · ${format.bytes(disk.total)} total` : "\u00a0"}</div>
    <div class={["meter sk", disk && disk.free / disk.total < 0.1 && "low"]}
         title={disk && `Models: ${format.bytes(modelBytes)} · Other data: ${format.bytes(otherBytes)} · Free: ${format.bytes(disk.free)}`}>
      <div class="mine" style:width={percent(modelBytes)}></div>
      <div class="other" style:width={percent(otherBytes)}></div>
    </div>
  </div>
</div>
