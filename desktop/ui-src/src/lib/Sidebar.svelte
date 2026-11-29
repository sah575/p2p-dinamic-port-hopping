<script lang="ts">
  import type { Contact } from "./api";
  import type { Model } from "./state";

  let {
    contacts,
    model,
    me,
    onSelect,
    onAdd,
    onSettings,
    onArchive,
  }: {
    contacts: Contact[];
    model: Model;
    me: { peer_id: string | null; nickname: string | null };
    onSelect: (peer: string) => void;
    onAdd: () => void;
    onSettings: () => void;
    onArchive: () => void;
  } = $props();

  // Çevrimiçiler üstte, sonra ada göre.
  const sorted = $derived(
    [...contacts].sort((a, b) => {
      const oa = model.online[a.peer_id] ?? a.online;
      const ob = model.online[b.peer_id] ?? b.online;
      return Number(ob) - Number(oa) || a.name.localeCompare(b.name, "tr");
    }),
  );
</script>

<aside>
  <header>
    <div class="me">
      <span class="dot" class:on={model.serverOnline} title={model.serverOnline ? "Sunucuya bağlı" : "Sunucu yok"}></span>
      <div>
        <div class="nick">{me.nickname ? "@" + me.nickname : "hop4z"}</div>
        <div class="label">{model.serverOnline ? "çevrimiçi" : "bağlanılıyor…"}</div>
      </div>
    </div>
    <button class="ghost icon" title="Arşiv" aria-label="Arşiv" onclick={onArchive}>★</button>
    <button class="ghost icon" title="Ayarlar" aria-label="Ayarlar" onclick={onSettings}>⚙</button>
  </header>

  <button class="add" onclick={onAdd}>
    + Arkadaş ekle
    {#if model.incomingRequests > 0}<span class="badge" aria-label="bekleyen istek">{model.incomingRequests}</span>{/if}
  </button>

  <div class="label section">Kişiler</div>
  <ul>
    {#each sorted as c (c.peer_id)}
      {@const online = model.online[c.peer_id] ?? c.online}
      {@const path = model.paths[c.peer_id]}
      <li>
        <button class="contact" class:sel={c.peer_id === model.selected} onclick={() => onSelect(c.peer_id)}>
          <span class="dot" class:on={online}></span>
          <span class="name">{c.name}</span>
          {#if path?.reconnecting != null}<span class="path reconnect" title="Bağlantı yeniden kuruluyor">↻</span>
          {:else if path}<span class="path" class:relay={path.kind === "relay"}>{path.kind === "relay" ? "relay" : "P2P"}</span>{/if}
          {#if model.unread[c.peer_id]}<span class="badge">{model.unread[c.peer_id]}</span>{/if}
        </button>
      </li>
    {:else}
      <li class="empty muted">Henüz kişi yok. “Arkadaş ekle” ile kullanıcı adıyla ya da QR ile ekle.</li>
    {/each}
  </ul>
</aside>

<style>
  aside { width: 260px; flex: none; background: var(--surface); border-right: 1px solid var(--border); display: flex; flex-direction: column; }
  header { display: flex; align-items: center; justify-content: space-between; padding: 14px; border-bottom: 1px solid var(--border); }
  .me { display: flex; gap: 10px; align-items: center; }
  .nick { font-weight: 600; }
  .icon { padding: 4px 10px; font-size: 16px; }
  .add { margin: 12px 14px 4px; display: flex; justify-content: center; gap: 8px; align-items: center; }
  .section { padding: 14px 14px 6px; }
  ul { list-style: none; margin: 0; padding: 0 8px 8px; overflow: auto; flex: 1; }
  .contact {
    width: 100%; display: flex; align-items: center; gap: 8px; padding: 8px 10px; background: transparent;
    color: var(--text); border-radius: 8px; text-align: left;
  }
  .contact:hover:not(:disabled) { background: var(--surface2); }
  .contact.sel { background: var(--surface3); }
  .name { flex: 1; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .dot { width: 8px; height: 8px; border-radius: 50%; background: var(--surface3); flex: none; }
  .dot.on { background: var(--ok); box-shadow: 0 0 6px rgba(22, 163, 74, 0.7); }
  .path { font: 600 9px var(--mono); padding: 2px 5px; border-radius: 5px; background: rgba(22, 163, 74, 0.15); color: #4ade80; }
  .path.relay { background: rgba(217, 119, 6, 0.15); color: #fbbf24; }
  .path.reconnect { background: rgba(239, 68, 68, 0.15); color: #f87171; }
  .badge { min-width: 18px; padding: 1px 6px; border-radius: 9px; background: var(--red); color: #fff; font-size: 11px; text-align: center; }
  .empty { padding: 10px; font-size: 13px; }
</style>
