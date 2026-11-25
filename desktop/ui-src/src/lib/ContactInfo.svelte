<script lang="ts">
  // Kişi ayrıntısı: güvenlik numarası ve doğrulama.
  import { onMount } from "svelte";
  import { api, errText, type Detail } from "./api";
  import { groupSafety } from "./state";

  let { peer, onClose, onToast }: { peer: string; onClose: () => void; onToast: (t: string) => void } = $props();

  let d = $state<Detail | null>(null);
  let error = $state<string | null>(null);

  const SOURCE: Record<Detail["source"], string> = {
    qr: "QR ile eşleşme",
    server: "sunucu (kullanıcı adı)",
    pair: "yerel ağda eşleşme",
    manual: "elle eklendi",
    unknown: "bilinmiyor",
  };

  onMount(async () => {
    try {
      d = await api.contactDetail(peer);
    } catch (e) {
      error = errText(e);
    }
  });

  async function setVerified(v: boolean) {
    if (!d) return;
    try {
      await api.setVerified(d.peer_id, v);
      d = { ...d, verified: v };
      onToast(v ? `✓ ${d.name} doğrulandı` : `${d.name} doğrulanmamış olarak işaretlendi`);
    } catch (e) {
      error = errText(e);
    }
  }
</script>

<div class="dialog-backdrop" role="presentation" onclick={(e) => e.target === e.currentTarget && onClose()}>
  <div class="dialog" role="dialog" aria-modal="true" aria-labelledby="info-title">
    <div class="row">
      <h2 id="info-title">{d?.name ?? "Kişi"}</h2>
      <div class="spacer"></div>
      <button class="ghost" onclick={onClose} aria-label="Kapat">✕</button>
    </div>
    {#if d}
      <dl>
        <dt class="label">kullanıcı adı</dt><dd>{d.nickname ? "@" + d.nickname : "—"}</dd>
        <dt class="label">peer id</dt><dd class="mono small">{d.peer_id}</dd>
        <dt class="label">eklenme</dt><dd>{SOURCE[d.source]}</dd>
        <dt class="label">durum</dt>
        <dd>{#if d.verified}<span class="ok">✓ doğrulandı</span>{:else}<span class="warn">doğrulanmadı</span>{/if}</dd>
      </dl>
      <div class="label">güvenlik numarası</div>
      <div class="safety mono">{#each groupSafety(d.safety_number) as g}<span>{g}</span>{/each}</div>
      <p class="muted small">
        Bu numara ikinizin anahtarlarından hesaplanır ve iki ekranda aynı görünmelidir. Arkadaşınla telefonda ya da yüz
        yüze karşılaştır; aynıysa araya kimse girmemiştir.
      </p>
      {#if d.verified}
        <button class="ghost" onclick={() => setVerified(false)}>Doğrulamayı kaldır</button>
      {:else}
        <button onclick={() => setVerified(true)}>Numaralar aynı — doğrulandı işaretle</button>
      {/if}
    {/if}
    {#if error}<p class="error" role="alert">{error}</p>{/if}
  </div>
</div>

<style>
  dl { display: grid; grid-template-columns: max-content 1fr; gap: 6px 14px; margin: 0; align-items: baseline; }
  dd { margin: 0; word-break: break-all; }
  .safety { display: flex; gap: 12px; font-size: 18px; letter-spacing: 1px; justify-content: center; padding: 10px; background: var(--surface2); border-radius: 10px; }
  .warn { color: #fbbf24; }
  .small { font-size: 12px; }
  p { margin: 0; }
</style>
