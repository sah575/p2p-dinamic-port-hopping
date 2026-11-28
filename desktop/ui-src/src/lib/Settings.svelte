<script lang="ts">
  import { onMount } from "svelte";
  import { api, errText, type AppInfo, type Settings } from "./api";
  import { deleteConfirmed } from "./state";

  let {
    onClose,
    onToast,
    onDeleted,
  }: { onClose: () => void; onToast: (t: string) => void; onDeleted: () => void } = $props();

  let s = $state<Settings | null>(null);
  let info = $state<AppInfo | null>(null);
  let error = $state<string | null>(null);
  let nick = $state("");
  let nickBusy = $state(false);
  let nickError = $state<string | null>(null);

  // Hesap silme: iki adım (uyarı → kullanıcı adını yazarak onay).
  let delStep = $state<0 | 1 | 2>(0);
  let delTyped = $state("");
  let delBusy = $state(false);
  let delError = $state<string | null>(null);
  const delTarget = $derived(info ? (info.nickname ?? info.peer_id) : null);
  const delOk = $derived(deleteConfirmed(delTyped, delTarget));

  function cancelDelete() {
    delStep = 0;
    delTyped = "";
    delError = null;
  }

  async function deleteAccount(e: SubmitEvent) {
    e.preventDefault();
    if (!delOk) return;
    delBusy = true;
    delError = null;
    try {
      await api.deleteAccount(delTyped);
      onToast("Hesabın silindi; bu cihazdaki veriler de silindi");
      onDeleted();
    } catch (err) {
      delError = errText(err);
    } finally {
      delBusy = false;
    }
  }

  onMount(async () => {
    try {
      [s, info] = await Promise.all([api.getSettings(), api.appInfo()]);
      nick = info.nickname ?? "";
    } catch (e) {
      error = errText(e);
    }
  });

  async function changeNick(e: SubmitEvent) {
    e.preventDefault();
    if (!info) return;
    nickBusy = true;
    nickError = null;
    try {
      const saved = await api.setNickname(nick);
      info = { ...info, nickname: saved };
      nick = saved;
      onToast(`Kullanıcı adın artık @${saved}`);
    } catch (err) {
      nickError = errText(err);
    } finally {
      nickBusy = false;
    }
  }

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
      <label>
        <span class="label">mesajlar silinsin: teslimden {s.msg_ttl_min} dk sonra</span>
        <input type="range" min="1" max="60" step="1" bind:value={s.msg_ttl_min} />
        <span class="hint muted">
          Mesajlar sunucuda hiç tutulmaz; bu süre dolunca iki tarafta da, uygulamadan çıkınca da silinir. Yeni mesajlarda geçerli.
        </span>
      </label>
      <label class="check"><input type="checkbox" bind:checked={s.notifications} /> Pencere arkadayken gelen mesaja bildirim</label>
      <label class="check"><input type="checkbox" bind:checked={s.preview} disabled={!s.notifications} /> Bildirimde mesaj içeriğini göster</label>
      <button onclick={save}>Kaydet</button>
    {/if}
    {#if info}
      <form class="nick" onsubmit={changeNick}>
        <span class="label">kullanıcı adı</span>
        <div class="row">
          <span class="at">@</span>
          <input bind:value={nick} maxlength="20" autocomplete="off" aria-label="Kullanıcı adı" />
          <button disabled={nickBusy || !nick.trim() || nick.trim().toLowerCase() === info.nickname}>Değiştir</button>
        </div>
        <span class="hint muted">3–20 karakter: a–z, 0–9 ve _. Her ad tek bir kişiye ait; bıraktığın ad 30 gün boyunca başkasına verilmez. Arkadaşların seni yeni adınla görür.</span>
        {#if nickError}<span class="error" role="alert">{nickError}</span>{/if}
      </form>
      <div class="label">bu cihaz</div>
      <dl>
        <dt class="label">sürüm</dt>
        <dd class="mono">v{info.version} <span class="muted small">· derleme {info.build} · {info.commit}</span></dd>
        <dt class="label">kullanıcı</dt><dd>{info.nickname ? "@" + info.nickname : "—"}</dd>
        <dt class="label">peer id</dt><dd class="mono small">{info.peer_id ?? "—"}</dd>
        <dt class="label">sunucu</dt><dd class="mono small">{info.server ?? "—"}</dd>
        <dt class="label">anahtarlar</dt><dd class="small">{info.key_store ?? "—"}</dd>
        <dt class="label">klasör</dt><dd class="mono small">{info.home}</dd>
      </dl>
      <section class="delete" aria-labelledby="del-title">
        <span class="label" id="del-title">hesabı sil</span>
        {#if delStep === 0}
          <div><button class="danger" onclick={() => (delStep = 1)}>Hesabı sil…</button></div>
        {:else if delStep === 1}
          <p class="small">
            Bu işlem <strong>geri alınamaz</strong>. Sunucudaki hesabın, arkadaşlıkların ve bekleyen isteklerin silinir;
            çevrimiçi arkadaşların seni çevrimdışı görür. {#if info.nickname}@{info.nickname} adı 30 gün boyunca kimseye verilmez.{/if}
            Ardından bu cihazdaki kimliğin, kişilerin, giden kutun, arşivin ve sesli mesajların silinir; uygulama kurulum ekranına döner.
          </p>
          <div class="row">
            <button class="ghost" onclick={cancelDelete}>Vazgeç</button>
            <button class="danger" onclick={() => (delStep = 2)}>Anladım, devam et</button>
          </div>
        {:else}
          <form class="col" onsubmit={deleteAccount}>
            <span class="small">Onaylamak için kullanıcı adını yaz: <strong class="mono">{info.nickname ? "@" + info.nickname : delTarget}</strong></span>
            <input bind:value={delTyped} autocomplete="off" aria-label="Onay için kullanıcı adı" disabled={delBusy} />
            <div class="row">
              <button type="button" class="ghost" onclick={cancelDelete} disabled={delBusy}>Vazgeç</button>
              <button class="danger" disabled={!delOk || delBusy}>{delBusy ? "Siliniyor…" : "Hesabımı kalıcı olarak sil"}</button>
            </div>
          </form>
        {/if}
        {#if delError}<span class="error" role="alert">{delError}</span>{/if}
      </section>
    {/if}
    {#if error}<p class="error" role="alert">{error}</p>{/if}
  </div>
</div>

<style>
  .nick { display: flex; flex-direction: column; gap: 6px; }
  .delete { display: flex; flex-direction: column; gap: 8px; border-top: 1px solid var(--border); padding-top: 12px; }
  .delete .row { display: flex; gap: 8px; justify-content: flex-end; }
  .delete .col { display: flex; flex-direction: column; gap: 8px; }
  .nick .row { display: flex; gap: 6px; align-items: center; }
  .nick input { flex: 1; }
  .at { color: var(--muted, #888); }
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
