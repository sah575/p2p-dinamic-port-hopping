<script lang="ts">
  // Arkadaş ekleme: kullanıcı adıyla arama ve istek, bekleyen istekler, QR göster / QR ile ekle.
  import { onMount } from "svelte";
  import { api, errText, type Found, type PairOffer, type Pending } from "./api";
  import { groupSafety } from "./state";

  let { onClose, onToast }: { onClose: () => void; onToast: (t: string) => void } = $props();

  let tab = $state<"name" | "qr" | "join">("name");
  let query = $state("");
  let found = $state<Found | null | undefined>(undefined);
  let pending = $state<Pending[]>([]);
  let offer = $state<PairOffer | null>(null);
  let link = $state("");
  let busy = $state(false);
  let error = $state<string | null>(null);

  async function guard(f: () => Promise<void>) {
    busy = true;
    error = null;
    try {
      await f();
    } catch (e) {
      error = errText(e);
    } finally {
      busy = false;
    }
  }

  const loadPending = () => guard(async () => { pending = await api.requests(); });
  onMount(loadPending);

  const search = (e: SubmitEvent) => {
    e.preventDefault();
    guard(async () => { found = await api.find(query.trim()); });
  };

  const request = (nick: string) =>
    guard(async () => {
      const r = await api.sendRequest(nick);
      onToast(r.added ? `✓ ${r.name} ile arkadaş oldunuz` : `İstek gönderildi: ${r.name}`);
      await loadPending();
    });

  const respond = (p: Pending, accept: boolean) =>
    guard(async () => {
      const name = await api.respond(p.peer_id, accept);
      onToast(accept ? `✓ ${name ?? p.nickname} ile arkadaş oldunuz` : "İstek reddedildi");
      await loadPending();
    });

  const showQr = () => guard(async () => { offer = await api.pairOffer(); });

  const join = (e: SubmitEvent) => {
    e.preventDefault();
    guard(async () => {
      const name = await api.pairJoin(link.trim());
      onToast(`✓ ${name} doğrulanmış olarak eklendi; istek gönderildi`);
      link = "";
      onClose();
    });
  };

  const incoming = $derived(pending.filter((p) => p.incoming));
  const outgoing = $derived(pending.filter((p) => !p.incoming));
</script>

<div class="dialog-backdrop" role="presentation" onclick={(e) => e.target === e.currentTarget && onClose()}>
  <div class="dialog" role="dialog" aria-modal="true" aria-labelledby="add-title">
    <div class="row">
      <h2 id="add-title">Arkadaş ekle</h2>
      <div class="spacer"></div>
      <button class="ghost" onclick={onClose} aria-label="Kapat">✕</button>
    </div>

    <div class="tabs" role="tablist">
      <button role="tab" class:on={tab === "name"} aria-selected={tab === "name"} onclick={() => (tab = "name")}>Kullanıcı adı</button>
      <button role="tab" class:on={tab === "qr"} aria-selected={tab === "qr"} onclick={() => { tab = "qr"; if (!offer) showQr(); }}>QR göster</button>
      <button role="tab" class:on={tab === "join"} aria-selected={tab === "join"} onclick={() => (tab = "join")}>QR ile ekle</button>
    </div>

    {#if tab === "name"}
      <form class="row" onsubmit={search}>
        <input bind:value={query} placeholder="@kullanıcı_adı" autocomplete="off" aria-label="Kullanıcı adı" />
        <button disabled={busy || !query.trim()}>Ara</button>
      </form>
      {#if found === null}
        <p class="muted">Bulunamadı.</p>
      {:else if found}
        <div class="card">
          <div class="row"><strong>@{found.nickname}</strong><div class="spacer"></div>
            {#if found.contact}<span class="muted">kişi listende: {found.contact}</span>
            {:else}<button disabled={busy} onclick={() => request(found!.nickname)}>İstek gönder</button>{/if}
          </div>
          <div class="label">güvenlik numarası</div>
          <div class="safety mono">{#each groupSafety(found.safety_number) as g}<span>{g}</span>{/each}</div>
          <p class="muted small">Arkadaşınla bu numarayı (telefonda ya da yüz yüze) karşılaştırınca kişiyi doğrulanmış işaretleyebilirsin. Yan yanaysanız QR daha kolay.</p>
        </div>
      {/if}

      {#if incoming.length}
        <div class="label">gelen istekler</div>
        {#each incoming as p (p.peer_id)}
          <div class="req">
            <span>{p.nickname ? "@" + p.nickname : p.peer_id}</span>
            {#if p.warning}<span class="error small">{p.warning}</span>{/if}
            <div class="spacer"></div>
            <button disabled={busy || !!p.warning} onclick={() => respond(p, true)}>Kabul</button>
            <button class="ghost" disabled={busy} onclick={() => respond(p, false)}>Reddet</button>
          </div>
        {/each}
      {/if}
      {#if outgoing.length}
        <div class="label">gönderdiğin istekler</div>
        {#each outgoing as p (p.peer_id)}
          <div class="req muted">{p.nickname ? "@" + p.nickname : p.peer_id} · bekliyor</div>
        {/each}
      {/if}
    {:else if tab === "qr"}
      <p class="muted small">Arkadaşın bu QR'ı okutsun ya da bağlantıyı “QR ile ekle”ye yapıştırsın. 10 dakika geçerli, tek kullanımlık. Okutunca ikiniz de birbirinizi doğrulanmış görürsünüz.</p>
      {#if offer}
        <img class="qr" src={offer.qr_data_url} alt="Eşleştirme QR kodu" />
        <input class="mono small" readonly value={offer.uri} onfocus={(e) => (e.currentTarget as HTMLInputElement).select()} aria-label="Eşleştirme bağlantısı" />
        <p class="muted small">{new Date(offer.expires_ms).toLocaleTimeString("tr-TR", { hour: "2-digit", minute: "2-digit" })}'e kadar geçerli. Eşleşince bildirim gelir.</p>
      {/if}
    {:else}
      <p class="muted small">Arkadaşının gösterdiği QR bağlantısını (hop2://pair?…) yapıştır.</p>
      <form class="col" onsubmit={join}>
        <input bind:value={link} class="mono small" placeholder="hop2://pair?..." autocomplete="off" aria-label="Eşleştirme bağlantısı" />
        <button disabled={busy || !link.trim().startsWith("hop2://pair?")}>Eşleş</button>
      </form>
    {/if}

    {#if error}<p class="error" role="alert">{error}</p>{/if}
  </div>
</div>

<style>
  .tabs { display: flex; gap: 4px; background: var(--surface2); padding: 4px; border-radius: 10px; }
  .tabs button { flex: 1; background: transparent; color: var(--text2); padding: 6px; }
  .tabs button.on { background: var(--surface3); color: var(--text); }
  .card { background: var(--surface2); border-radius: 10px; padding: 12px; display: flex; flex-direction: column; gap: 8px; }
  .safety { display: flex; gap: 10px; font-size: 15px; letter-spacing: 1px; }
  .req { display: flex; gap: 8px; align-items: center; padding: 6px 0; flex-wrap: wrap; }
  .qr { width: 240px; height: 240px; align-self: center; background: #fff; border-radius: 10px; padding: 6px; }
  .small { font-size: 12px; }
  .col { display: flex; flex-direction: column; gap: 8px; }
  p { margin: 0; }
</style>
