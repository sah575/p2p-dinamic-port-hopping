<script lang="ts">
  // İlk açılış: kimlik → sunucu → hesap. Her adım yalnızca eksikse gösterilir.
  import { untrack } from "svelte";
  import { api, errText, type Setup } from "./api";

  let { info, onDone }: { info: Setup; onDone: () => void } = $props();

  let busy = $state(false);
  let error = $state<string | null>(null);
  let created = $state<{ peer_id: string; key_store: string } | null>(null);
  // Form alanları yalnızca ilk değerlerini alır (sonra kullanıcı düzenler).
  let server = $state(untrack(() => info.server ?? info.default_server));
  let pin = $state(untrack(() => info.default_pin));
  let nickname = $state("");
  let invite = $state("");
  let customServer = $state(false);

  const step = $derived(
    !info.has_identity ? "identity" : !info.has_server ? "server" : info.registered === false ? "account" : "start",
  );

  async function run(f: () => Promise<unknown>) {
    busy = true;
    error = null;
    try {
      await f();
      onDone();
    } catch (e) {
      error = errText(e);
    } finally {
      busy = false;
    }
  }

  const nickOk = $derived(/^[a-z0-9_]{3,20}$/.test(nickname.trim().toLowerCase()));
</script>

<div class="wrap">
  <div class="card">
    <div class="brand">
      <svg class="logo" viewBox="0 0 100 100" aria-hidden="true">
        <rect width="100" height="100" rx="24" fill="#4F46E5" />
        <rect x="20" y="60" width="12" height="20" rx="3" fill="#fff" fill-opacity="0.45" />
        <rect x="44" y="52" width="12" height="28" rx="3" fill="#fff" fill-opacity="0.45" />
        <rect x="68" y="60" width="12" height="20" rx="3" fill="#fff" />
        <path d="M26 53 Q46 4 66.5 41" fill="none" stroke="#22D3EE" stroke-width="4.2" stroke-linecap="round" stroke-dasharray="0 7.6" />
        <circle cx="74" cy="47" r="8" fill="#22D3EE" />
      </svg>
      <div>
        <h1>hop4z</h1>
        <p class="muted">Uçtan uca şifreli, portu sürekli değişen P2P mesajlaşma</p>
      </div>
    </div>

    <ol class="steps" aria-label="Kurulum adımları">
      <li class:done={info.has_identity} class:now={step === "identity"}>Kimlik</li>
      <li class:done={info.has_server} class:now={step === "server"}>Sunucu</li>
      <li class:done={info.registered === true} class:now={step === "account"}>Hesap</li>
    </ol>

    {#if step === "identity"}
      <p>Bu cihaz için bir kimlik (anahtar çifti) oluşturulacak. Gizli anahtar cihazdan çıkmaz;
        işletim sisteminin anahtar zincirinde saklanır.</p>
      <button disabled={busy} onclick={() => run(async () => (created = await api.createIdentity()))}>
        Kimlik oluştur
      </button>
    {:else if step === "server"}
      {#if created}<p class="ok">✓ Kimlik oluşturuldu ({created.key_store}).</p>{/if}
      <p>Arkadaşlarını bulmak ve bağlantı kurmak için bir buluşma sunucusu kullanılır. Sunucu
        mesajlarını göremez.</p>
      {#if !customServer}
        <div class="server-box">
          <span class="label">Varsayılan sunucu</span>
          <span class="mono">{server}</span>
        </div>
        <div class="row">
          <button disabled={busy} onclick={() => run(() => api.setServer(server, pin))}>Bu sunucuyu kullan</button>
          <button class="ghost" onclick={() => (customServer = true)}>Başka sunucu</button>
        </div>
      {:else}
        <label><span class="label">Adres (ip:port)</span><input bind:value={server} /></label>
        <label><span class="label">Parmak izi (sha256:…)</span><input class="mono" bind:value={pin} /></label>
        <button disabled={busy || !server || !pin} onclick={() => run(() => api.setServer(server, pin))}>Kaydet</button>
      {/if}
    {:else if step === "account"}
      <p>Hesap aç: arkadaşların seni bu adla bulur. Sunucu kapalı olduğu için davet kodu gerekir.</p>
      <label>
        <span class="label">Kullanıcı adı</span>
        <input bind:value={nickname} placeholder="ör. ayse_k" autocomplete="off" maxlength="20" />
      </label>
      {#if nickname && !nickOk}<p class="hint error">3–20 karakter; küçük harf, rakam ve _.</p>{/if}
      <label>
        <span class="label">Davet kodu</span>
        <input bind:value={invite} class="mono" autocomplete="off" />
      </label>
      <button disabled={busy || !nickOk} onclick={() => run(() => api.register(nickname.trim().toLowerCase(), invite.trim() || null))}>
        Hesap aç
      </button>
    {:else}
      <p>{info.registered === null ? "Sunucuya ulaşılamadı; yine de başlatılıyor." : `Hesap hazır${info.nickname ? ` (@${info.nickname})` : ""}.`}</p>
      <button disabled={busy} onclick={() => run(() => api.start())}>Başla</button>
    {/if}

    {#if error}<p class="error" role="alert">{error}</p>{/if}
  </div>
</div>

<style>
  .wrap { height: 100%; display: flex; align-items: center; justify-content: center; padding: 24px; }
  .card {
    width: min(460px, 100%); background: var(--surface); border: 1px solid var(--border);
    border-radius: 16px; padding: 28px; display: flex; flex-direction: column; gap: 14px;
  }
  .brand { display: flex; gap: 14px; align-items: center; }
  .logo { width: 52px; height: 52px; flex: none; }
  h1 { margin: 0; font-size: 24px; letter-spacing: 0.5px; }
  .brand p { margin: 2px 0 0; font-size: 13px; }
  .steps { display: flex; gap: 6px; padding: 0; margin: 4px 0; list-style: none; counter-reset: s; }
  .steps li {
    flex: 1; text-align: center; padding: 6px 0; border-radius: 8px; font: 600 11px var(--mono);
    letter-spacing: 0.5px; text-transform: uppercase; background: var(--surface2); color: var(--text3);
  }
  .steps li.now { background: var(--accent); color: #fff; }
  .steps li.done { color: #4ade80; }
  p { margin: 0; }
  label { display: flex; flex-direction: column; gap: 6px; }
  .server-box { display: flex; flex-direction: column; gap: 4px; padding: 12px; border-radius: 10px; background: var(--surface2); }
  .hint { font-size: 12px; margin-top: -8px; }
</style>
