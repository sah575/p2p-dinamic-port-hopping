<script lang="ts">
  import { tick } from "svelte";
  import { api, errText, type Contact, type Msg } from "./api";
  import { quoteAuthor, remainingText, snippetOf, statusMark, timeText, type Model } from "./state";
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
  let input = $state<HTMLInputElement | null>(null);
  /** Yanıtlanan mesaj (Faz 5.3). */
  let replyTo = $state<Msg | null>(null);
  /** Sağ tık / basılı tutma menüsü. */
  let menu = $state<{ x: number; y: number; msg: Msg } | null>(null);
  let flashId = $state<string | null>(null);
  /** Arşivlenmiş mesaj kimlikleri (★; Faz 5.4). */
  let archived = $state<Set<string>>(new Set());
  /** Seçim kipi: birden çok mesajı arşivlemek için. */
  let selecting = $state(false);
  let picked = $state<Set<string>>(new Set());

  const path = $derived(contact ? model.paths[contact.peer_id] : undefined);
  const online = $derived(contact ? (model.online[contact.peer_id] ?? contact.online) : false);

  // Kişi değişince yanıt, menü ve seçim sıfırlanır; arşiv işaretleri yüklenir.
  $effect(() => {
    const peer = contact?.peer_id;
    replyTo = null;
    menu = null;
    selecting = false;
    picked = new Set();
    archived = new Set();
    if (peer) loadArchived(peer);
  });

  async function loadArchived(peer: string) {
    try {
      const ids = await api.archiveIds(peer);
      if (contact?.peer_id === peer) archived = new Set(ids);
    } catch {
      // Arşiv okunamazsa yalnızca ★ görünmez.
    }
  }

  async function archiveIds(ids: string[]) {
    if (!contact || !ids.length) return;
    const peer = contact.peer_id;
    try {
      const n = await api.archiveAdd(peer, ids);
      archived = new Set([...archived, ...ids]);
      onError(n ? `★ ${n} mesaj arşivlendi (yalnızca bu cihazda)` : "Zaten arşivde");
    } catch (err) {
      onError(errText(err));
    }
    selecting = false;
    picked = new Set();
  }

  function startSelect(m: Msg) {
    menu = null;
    selecting = true;
    picked = new Set(canReply(m) ? [m.id] : []);
  }

  function togglePick(m: Msg) {
    if (!selecting || !canReply(m)) return;
    const p = new Set(picked);
    if (p.has(m.id)) p.delete(m.id);
    else p.add(m.id);
    picked = p;
  }

  // Yanıtlanan mesajın süresi dolup silinirse yanıt çubuğu da kalkar.
  $effect(() => {
    if (replyTo && !model.messages.some((x) => x.id === replyTo!.id)) replyTo = null;
  });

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
      const reply = replyTo ? { id: replyTo.id, text: replyTo.text } : null;
      const r = await api.send(contact.peer_id, t, reply);
      text = "";
      replyTo = null;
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

  const canReply = (m: Msg) => m.id !== "";

  function startReply(m: Msg) {
    if (!canReply(m)) return;
    replyTo = m;
    menu = null;
    tick().then(() => input?.focus());
  }

  async function copy(m: Msg) {
    menu = null;
    try {
      await navigator.clipboard.writeText(m.text);
    } catch {
      onError("Panoya kopyalanamadı");
    }
  }

  function openMenu(e: MouseEvent, m: Msg) {
    e.preventDefault();
    menu = { x: e.clientX, y: e.clientY, msg: m };
  }

  // Basılı tutma (dokunmatik ekran ya da uzun tıklama): 500 ms.
  let pressTimer: ReturnType<typeof setTimeout> | null = null;
  /** Basılı tutma menüyü açtıysa bırakınca gelen tıklama menüyü kapatmasın. */
  let swallowClick = false;
  function pressStart(e: PointerEvent, m: Msg) {
    if (e.button !== 0) return;
    const { clientX: x, clientY: y } = e;
    pressTimer = setTimeout(() => {
      menu = { x, y, msg: m };
      swallowClick = true;
    }, 500);
  }
  function windowClick() {
    if (swallowClick) {
      swallowClick = false;
      return;
    }
    menu = null;
  }
  function pressEnd() {
    if (pressTimer) clearTimeout(pressTimer);
    pressTimer = null;
  }

  /** Alıntıya tıklayınca asıl mesaja kaydır (hâlâ duruyorsa). */
  function jumpTo(id: string) {
    const el = list?.querySelector<HTMLElement>(`[data-id="${CSS.escape(id)}"]`);
    if (!el) {
      onError("Alıntılanan mesajın süresi dolmuş, silinmiş");
      return;
    }
    el.scrollIntoView({ behavior: "smooth", block: "center" });
    flashId = id;
    setTimeout(() => (flashId = null), 1200);
  }

  function onKey(e: KeyboardEvent) {
    if (e.key === "Escape") {
      if (menu) menu = null;
      else if (selecting) {
        selecting = false;
        picked = new Set();
      } else if (replyTo) replyTo = null;
    }
  }
</script>

<svelte:window onkeydown={onKey} onclick={windowClick} />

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
        <li
          class={m.dir}
          class:flash={flashId === m.id}
          class:picked={picked.has(m.id)}
          class:selecting
          data-id={m.id}
          oncontextmenu={(e) => openMenu(e, m)}
          onpointerdown={(e) => pressStart(e, m)}
          onpointerup={pressEnd}
          onpointerleave={pressEnd}
        >
          {#if selecting && canReply(m)}
            <label class="pick">
              <input type="checkbox" checked={picked.has(m.id)} onchange={() => togglePick(m)} aria-label="Mesajı seç" />
              seç
            </label>
          {/if}
          {#if m.reply}
            {@const who = quoteAuthor(m.reply.id, model.messages, contact.name)}
            <button class="quote" type="button" onclick={() => jumpTo(m.reply!.id)} title="Asıl mesaja git">
              {#if who}<span class="who">{who}</span>{/if}
              <span class="snip">{m.reply.snippet}</span>
            </button>
          {/if}
          <span class="text">{m.text}</span>
          <span class="meta">
            {#if archived.has(m.id)}<span class="star" title="Arşivde (bu cihazda kalır)">★</span>{/if}
            {#if m.expires_ms != null}<span class="ttl" title="Bu kadar süre sonra iki tarafta da silinir">⏱ {remainingText(m.expires_ms, now)}</span>{/if}
            {timeText(m.at_ms)} {m.dir === "out" ? statusMark(m.status) : ""}
          </span>
          {#if canReply(m) && !selecting}
            <button class="reply-btn" type="button" onclick={() => startReply(m)} aria-label="Yanıtla" title="Yanıtla">↩</button>
          {/if}
        </li>
      {:else}
        <li class="none muted">
          Henüz mesaj yok. Mesajlar uçtan uca şifreli ve sunucuda tutulmaz; teslimden sonra (Ayarlar'daki süre kadar)
          iki tarafta da silinir, uygulamadan çıkınca da silinir. Karşı tarafın ekran görüntüsü almasını engellemez.
          Bir mesajı yanıtlamak için üzerine sağ tıkla ya da basılı tut.
        </li>
      {/each}
    </ol>

    {#if menu}
      <div class="menu" role="menu" style:left="{menu.x}px" style:top="{menu.y}px">
        {#if canReply(menu.msg)}<button role="menuitem" onclick={() => startReply(menu!.msg)}>↩ Yanıtla</button>{/if}
        <button role="menuitem" onclick={() => copy(menu!.msg)}>⧉ Kopyala</button>
        {#if canReply(menu.msg)}
          <button role="menuitem" onclick={() => archiveIds([menu!.msg.id])}>★ Arşivle</button>
          <button role="menuitem" onclick={() => startSelect(menu!.msg)}>☐ Seç…</button>
        {/if}
      </div>
    {/if}

    {#if selecting}
      <div class="reply-bar">
        <div class="reply-body"><span class="who">{picked.size} mesaj seçildi</span><span class="snip">Arşivlenecek mesajları işaretle</span></div>
        <button disabled={!picked.size} onclick={() => archiveIds([...picked])}>★ Arşivle</button>
        <button class="ghost" onclick={() => { selecting = false; picked = new Set(); }}>İptal</button>
      </div>
    {:else if replyTo}
      <div class="reply-bar">
        <div class="reply-body">
          <span class="who">{replyTo.dir === "out" ? "Sen" : contact.name}</span>
          <span class="snip">{snippetOf(replyTo.text)}</span>
        </div>
        <button class="ghost" onclick={() => (replyTo = null)} aria-label="Yanıtı iptal et">✕</button>
      </div>
    {/if}
    <form onsubmit={send}>
      <input
        bind:this={input}
        bind:value={text}
        placeholder={replyTo ? "Yanıt yaz…" : online ? "Mesaj yaz…" : "Çevrimdışı — mesaj kuyruğa alınır"}
        maxlength="4000"
        autocomplete="off"
        aria-label="Mesaj"
      />
      <button disabled={sending || !text.trim()}>Gönder</button>
    </form>
  {/if}
</section>

<style>
  section { flex: 1; display: flex; flex-direction: column; min-width: 0; position: relative; }
  .empty { flex: 1; display: flex; flex-direction: column; align-items: center; justify-content: center; gap: 8px; }
  .big { font-size: 48px; color: var(--surface3); }
  header { display: flex; align-items: center; gap: 8px; padding: 12px 18px; border-bottom: 1px solid var(--border); background: var(--surface); }
  .name { font-weight: 600; font-size: 15px; display: flex; gap: 8px; align-items: center; }
  ol { flex: 1; overflow: auto; list-style: none; margin: 0; padding: 16px 18px; display: flex; flex-direction: column; gap: 6px; }
  li { position: relative; max-width: 72%; padding: 7px 11px; border-radius: 12px; background: var(--surface3); display: flex; flex-direction: column; gap: 2px; user-select: text; transition: box-shadow 0.3s; }
  li.out { align-self: flex-end; background: var(--accent); color: #fff; }
  li.none { align-self: center; background: transparent; max-width: none; text-align: center; }
  li.flash { box-shadow: 0 0 0 3px #fbbf24; }
  .pick { display: flex; gap: 6px; align-items: center; font-size: 11px; opacity: 0.85; cursor: pointer; }
  .pick input { width: auto; flex: none; margin: 0; padding: 0; }
  li.picked { box-shadow: 0 0 0 2px #fbbf24; }
  .star { color: #fbbf24; opacity: 1; }
  .text { white-space: pre-wrap; word-break: break-word; }
  .meta { align-self: flex-end; font-size: 10px; opacity: 0.7; display: flex; gap: 6px; }
  .ttl { font-family: var(--mono); }
  .quote {
    all: unset; cursor: pointer; display: flex; flex-direction: column; gap: 1px; font-size: 12px;
    border-left: 3px solid currentColor; padding: 3px 8px; margin-bottom: 3px; border-radius: 4px;
    background: rgba(0, 0, 0, 0.18); opacity: 0.9;
  }
  .quote:focus-visible { outline: 2px solid #fbbf24; }
  .who { font-weight: 600; font-size: 11px; }
  .snip { white-space: pre-wrap; word-break: break-word; display: -webkit-box; -webkit-line-clamp: 3; line-clamp: 3; -webkit-box-orient: vertical; overflow: hidden; }
  .reply-btn {
    position: absolute; top: 50%; transform: translateY(-50%); padding: 2px 7px; font-size: 13px; opacity: 0;
    background: var(--surface2); color: inherit; border: 1px solid var(--border); border-radius: 999px;
  }
  li.in .reply-btn { right: -34px; }
  li.out .reply-btn { left: -34px; }
  li:hover .reply-btn, .reply-btn:focus-visible { opacity: 1; }
  .menu {
    position: fixed; z-index: 20; display: flex; flex-direction: column; min-width: 140px; padding: 4px;
    background: var(--surface2); border: 1px solid var(--border); border-radius: 8px; box-shadow: 0 6px 24px rgba(0, 0, 0, 0.4);
  }
  .menu button { all: unset; padding: 7px 10px; border-radius: 6px; cursor: pointer; font-size: 13px; }
  .menu button:hover, .menu button:focus-visible { background: var(--surface3); }
  .reply-bar { display: flex; align-items: center; gap: 8px; padding: 8px 18px 0; background: var(--surface); border-top: 1px solid var(--border); }
  .reply-body { flex: 1; min-width: 0; display: flex; flex-direction: column; border-left: 3px solid var(--accent); padding: 3px 10px; background: var(--surface2); border-radius: 4px; font-size: 12px; }
  .reply-bar + form { border-top: none; }
  form { display: flex; gap: 8px; padding: 12px 18px; border-top: 1px solid var(--border); background: var(--surface); }
</style>
