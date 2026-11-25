<script lang="ts">
  // Kişi ayrıntısı. (Güvenlik numarası / doğrulama arayüzden kaldırıldı — 2026-11-26 kararı;
  // arka uç duruyor, ileride yeniden konuşulacak.)
  import { onMount } from "svelte";
  import { api, errText, type Detail } from "./api";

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
      </dl>
    {/if}
    {#if error}<p class="error" role="alert">{error}</p>{/if}
  </div>
</div>

<style>
  dl { display: grid; grid-template-columns: max-content 1fr; gap: 6px 14px; margin: 0; align-items: baseline; }
  dd { margin: 0; word-break: break-all; }
  .small { font-size: 12px; }
  p { margin: 0; }
</style>
