<script lang="ts">
  import { tick } from "svelte";
  import { api, errText, type Contact } from "./api";
  import { remainingText, statusMark, timeText, type Model } from "./state";
  import PathPanel from "./PathPanel.svelte";

  let {
    contact,
    model,
    onInfo,
    onSent,
    onError,
  }: {
    contact: Contact | null;
    model: Model;
    onInfo: () => void;
    onSent: () => void;
    onError: (t: string) => void;
  } = $props();

  let text = $state("");
  let sending = $state(false);
  let connecting = $state(false);
  let list = $state<HTMLOListElement | null>(null);

  const path = $derived(contact ? model.paths[contact.peer_id] : undefined);
  const online = $derived(contact ? (model.online[contact.peer_id] ?? contact.online) : false);

  // Kalan süre göstergesi için saat (5 sn'de bir).
  let now = $state(Date.now());
  $effect(() => {
    const t = setInterval(() => (now = Date.now()), 5000);
    return () => clearInterval(t);
  });

  // Yeni mesajda en alta kaydır.
  $effect(() => {
    void model.messages.length;
    tick().then(() => list && (list.scrollTop = list.scrollHeight));
  });

  async function send(e: SubmitEvent) {
    e.preventDefault();
    const t = text.trim();
    if (!t || !contact) return;
    sending = true;
    try {
      const r = await api.send(contact.peer_id, t);
      text = "";
      if (r === "queued") onError(`${contact.name} çevrimdışı; mesaj kuyrukta, çevrimiçi olunca gidecek`);
      onSent();
    } catch (err) {
      onError(errText(err));
    } finally {
      sending = false;
    }
  }

  async function connect() {
    if (!contact) return;
    connecting = true;
    try {
      await api.connect(contact.peer_id);
    } catch (err) {
      onError(errText(err));
    } finally {
      connecting = false;
    }
  }
</script>

<section>
  {#if !contact}
    <div class="empty">
      <div class="big" aria-hidden="true">◉</div>
      <p class="muted">Sohbet etmek için soldan bir kişi seç.</p>
    </div>
  {:else}
    <header>
      <div>
        <div class="name">
          {contact.name}
        </div>
        <div class="label">{online ? "çevrimiçi" : "çevrimdışı"}{contact.nickname ? " · @" + contact.nickname : ""}</div>
      </div>
      <div class="spacer"></div>
      {#if !path && online}
        <button class="ghost" disabled={connecting} onclick={connect}>{connecting ? "Bağlanılıyor…" : "Bağlan"}</button>
      {/if}
      <button class="ghost" onclick={onInfo}>Bilgi</button>
    </header>

    <PathPanel {path} {online} />

    <ol bind:this={list} aria-label="Mesajlar">
      {#each model.messages as m (m.id + m.dir)}
        <li class={m.dir}>
          <span class="text">{m.text}</span>
          {#if m.reply}<span class="quote">{m.reply.snippet}</span>{/if}
          <span class="meta">
            {#if m.expires_ms != null}<span class="ttl" title="Bu kadar süre sonra iki tarafta da silinir">⏱ {remainingText(m.expires_ms, now)}</span>{/if}
            {timeText(m.at_ms)} {m.dir === "out" ? statusMark(m.status) : ""}
          </span>
        </li>
      {:else}
        <li class="none muted">
          Henüz mesaj yok. Mesajlar uçtan uca şifreli ve sunucuda tutulmaz; teslimden sonra (Ayarlar'daki süre kadar)
          iki tarafta da silinir, uygulamadan çıkınca da silinir. Karşı tarafın ekran görüntüsü almasını engellemez.
        </li>
      {/each}
    </ol>

    <form onsubmit={send}>
      <input
        bind:value={text}
        placeholder={online ? "Mesaj yaz…" : "Çevrimdışı — mesaj kuyruğa alınır"}
        maxlength="4000"
        autocomplete="off"
        aria-label="Mesaj"
      />
      <button disabled={sending || !text.trim()}>Gönder</button>
    </form>
  {/if}
</section>

<style>
  section { flex: 1; display: flex; flex-direction: column; min-width: 0; }
  .empty { flex: 1; display: flex; flex-direction: column; align-items: center; justify-content: center; gap: 8px; }
  .big { font-size: 48px; color: var(--surface3); }
  header { display: flex; align-items: center; gap: 8px; padding: 12px 18px; border-bottom: 1px solid var(--border); background: var(--surface); }
  .name { font-weight: 600; font-size: 15px; display: flex; gap: 8px; align-items: center; }
  ol { flex: 1; overflow: auto; list-style: none; margin: 0; padding: 16px 18px; display: flex; flex-direction: column; gap: 6px; }
  li { max-width: 72%; padding: 7px 11px; border-radius: 12px; background: var(--surface3); display: flex; flex-direction: column; gap: 2px; }
  li.out { align-self: flex-end; background: var(--accent); color: #fff; }
  li.none { align-self: center; background: transparent; max-width: none; text-align: center; }
  .text { white-space: pre-wrap; word-break: break-word; }
  .meta { align-self: flex-end; font-size: 10px; opacity: 0.7; display: flex; gap: 6px; }
  .ttl { font-family: var(--mono); }
  .quote { font-size: 12px; opacity: 0.8; border-left: 3px solid currentColor; padding: 2px 8px; margin-bottom: 2px; white-space: pre-wrap; word-break: break-word; }
  form { display: flex; gap: 8px; padding: 12px 18px; border-top: 1px solid var(--border); background: var(--surface); }
</style>
