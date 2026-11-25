<script lang="ts">
  // Bağlantı paneli: yol türü, adım, taşıma, yerel/karşı port ve son port değişimleri.
  import type { PathInfo } from "./state";

  let { path, online }: { path: PathInfo | undefined; online: boolean } = $props();

  const kind = $derived(
    !path ? null : path.reconnecting != null ? "reconnect" : path.silent ? "silent" : path.kind,
  );
</script>

<div class="panel" class:relay={kind === "relay"} class:warn={kind === "silent" || kind === "reconnect"}>
  {#if !path}
    <span class="label">bağlantı</span>
    <span class="muted">{online ? "oturum yok — mesaj gönderince ya da “Bağlan” ile kurulur" : "karşı taraf çevrimdışı"}</span>
  {:else}
    <span class="kind">
      {#if kind === "reconnect"}↻ yeniden bağlanılıyor (deneme {path.reconnecting})
      {:else if kind === "silent"}⚠ yol sınanıyor{path.emergency ? ` · acil durum ${path.emergency}` : ""}
      {:else if kind === "relay"}relay üzerinden
      {:else}doğrudan P2P{/if}
    </span>
    <span class="label">adım</span><span class="mono">{path.step ?? "—"}</span>
    <span class="label">taşıma</span><span class="mono">{path.transport ?? "—"}</span>
    <span class="label">port</span>
    <span class="mono">{path.localPort ?? "—"} → {path.peerPort ?? "—"}</span>
    {#if path.intervalMs}<span class="label">her</span><span class="mono">{path.intervalMs / 1000} sn</span>{/if}
    <div class="spacer"></div>
    <div class="hops" aria-label="Son port değişimleri">
      {#each path.hops as h (h.step)}
        <span class="hop" title={`adım ${h.step}: ${h.localPort ?? "—"} → ${h.peerPort}`}></span>
      {/each}
    </div>
  {/if}
</div>

<style>
  .panel {
    display: flex; align-items: center; gap: 8px; flex-wrap: wrap; padding: 7px 18px; font-size: 12px;
    border-bottom: 1px solid var(--border); background: var(--surface2);
  }
  .kind { font: 600 11px var(--mono); color: #4ade80; margin-right: 6px; }
  .relay .kind { color: #fbbf24; }
  .warn .kind { color: #f87171; }
  .hops { display: flex; gap: 3px; align-items: flex-end; height: 14px; }
  .hop { width: 6px; height: 14px; border-radius: 2px; background: var(--accent2); opacity: 0.35; }
  .hop:last-child { opacity: 1; animation: pulse 1.2s ease-out; }
  @keyframes pulse { from { transform: scaleY(0.3); } to { transform: scaleY(1); } }
</style>
