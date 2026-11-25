<script lang="ts">
  import { onMount } from "svelte";
  import { api, errText, type AppInfo, type Settings } from "./api";

  let { onClose, onToast }: { onClose: () => void; onToast: (t: string) => void } = $props();

  let s = $state<Settings | null>(null);
  let info = $state<AppInfo | null>(null);
  let error = $state<string | null>(null);

  onMount(async () => {
    try {
      [s, info] = await Promise.all([api.getSettings(), api.appInfo()]);
    } catch (e) {
      error = errText(e);
    }
  });

  async function save() {
    if (!s) return;
    try {
      const sent = await api.setSettings(s);
      onToast(
        sent > 0
          ? `Kaydedildi; yeni aralık açık ${sent} sohbete de önerildi (birkaç adım sonra iki tarafta geçerli)`
          : "Ayarlar kaydedildi",
      );
      onClose();
    } catch (e) {
      error = errText(e);
    }
  }
</script>

<div class="dialog-backdrop" role="presentation" onclick={(e) => e.target === e.currentTarget && onClose()}>
  <div class="dialog" role="dialog" aria-modal="true" aria-labelledby="set-title">
    <div class="row">
      <h2 id="set-title">Ayarlar</h2>
      <div class="spacer"></div>
      <button class="ghost" onclick={onClose} aria-label="Kapat">✕</button>
    </div>
    {#if s}
      <label>
        <span class="label">taşıma</span>
        <select bind:value={s.mode}>
          <option value="auto">Otomatik — önerilen</option>
          <option value="udp">Yalnızca UDP</option>
          <option value="tcp">TCP tercih et</option>
        </select>
        <span class="hint muted">
          TCP yalnızca iki cihaz arasında doğrudan yol varken (aynı yerel ağ ya da iki tarafta IPv6) kullanılabilir;
          karşı taraf NAT arkasındaysa ya da bağlantı relay üzerindeyse her zaman UDP kullanılır.
          {#if s.mode === "auto"}Otomatik: doğrudan yolda ağın durumuna göre UDP ve TCP arasında geçer.{/if}
        </span>
      </label>
      <label>
        <span class="label">port değiştirme aralığı: {s.interval_s} sn</span>
        <input type="range" min="5" max="60" step="1" bind:value={s.interval_s} />
        <span class="hint muted">
          Açık sohbetlerde iki tarafta da değişir; son değiştiren kazanır. Karşı taraf değiştirirse bu ayar da onun değerine geçer.
          Taşıma tercihi yeni oturumlarda geçerli.
        </span>
      </label>
      <label class="check"><input type="checkbox" bind:checked={s.notifications} /> Pencere arkadayken gelen mesaja bildirim</label>
      <label class="check"><input type="checkbox" bind:checked={s.preview} disabled={!s.notifications} /> Bildirimde mesaj içeriğini göster</label>
      <button onclick={save}>Kaydet</button>
    {/if}
    {#if info}
      <div class="label">bu cihaz</div>
      <dl>
        <dt class="label">sürüm</dt>
        <dd class="mono small">{info.version} · derleme {info.build} · {info.commit}</dd>
        <dt class="label">kullanıcı</dt><dd>{info.nickname ? "@" + info.nickname : "—"}</dd>
        <dt class="label">peer id</dt><dd class="mono small">{info.peer_id ?? "—"}</dd>
        <dt class="label">sunucu</dt><dd class="mono small">{info.server ?? "—"}</dd>
        <dt class="label">anahtarlar</dt><dd class="small">{info.key_store ?? "—"}</dd>
        <dt class="label">klasör</dt><dd class="mono small">{info.home}</dd>
      </dl>
    {/if}
    {#if error}<p class="error" role="alert">{error}</p>{/if}
  </div>
</div>

<style>
  label { display: flex; flex-direction: column; gap: 6px; }
  label.check { flex-direction: row; align-items: center; gap: 8px; }
  label.check input { width: auto; }
  input[type="range"] { padding: 0; }
  dl { display: grid; grid-template-columns: max-content 1fr; gap: 6px 14px; margin: 0; align-items: baseline; }
  dd { margin: 0; word-break: break-all; }
  .small { font-size: 12px; }
  .hint { font-size: 12px; }
  p { margin: 0; }
</style>
