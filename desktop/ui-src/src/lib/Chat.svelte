<script lang="ts">
  import { tick } from "svelte";
  import { api, errText, type Contact, type Msg } from "./api";
  import { getCurrentWebview } from "@tauri-apps/api/webview";
  import { fromBase64, MAX_SECONDS, startRecording, toBase64, type Recording } from "./recorder";
  import {
    filesOf,
    quoteAuthor,
    remainingText,
    sizeText,
    snippetOf,
    statusMark,
    timelineOf,
    timeText,
    type Model,
    type Xfer,
  } from "./state";
  import PathPanel from "./PathPanel.svelte";

  let {
    contact,
    model,
    onInfo,
    onSent,
    onError,
    onDismissFile,
  }: {
    contact: Contact | null;
    model: Model;
    onInfo: () => void;
    onSent: () => void;
    onError: (t: string) => void;
    onDismissFile: (fid: string) => void;
  } = $props();

  // Sesli mesaj (Faz 5.7).
  let rec = $state<Recording | null>(null);
  let recSec = $state(0);
  let recTimer: ReturnType<typeof setInterval> | null = null;
  let voiceUrls = $state<Record<string, string>>({});

  async function startRec() {
    try {
      rec = await startRecording();
      recSec = 0;
      recTimer = setInterval(() => {
        recSec = rec?.seconds() ?? 0;
        if (recSec >= MAX_SECONDS) sendRec();
      }, 250);
    } catch (err) {
      onError(errText(err));
    }
  }

  function stopTimer() {
    if (recTimer) clearInterval(recTimer);
    recTimer = null;
  }

  function cancelRec() {
    stopTimer();
    rec?.cancel();
    rec = null;
  }

  async function sendRec() {
    if (!rec || !contact) return;
    stopTimer();
    const r = rec;
    rec = null;
    try {
      const wav = await r.stop();
      if (wav.length < 44 + 16_000) {
        onError("Kayıt çok kısa");
        return;
      }
      await api.sendVoice(contact.peer_id, toBase64(wav));
    } catch (err) {
      onError(errText(err));
    }
  }

  async function play(x: Xfer) {
    try {
      const wav = fromBase64(await api.readVoice(x.fid));
      voiceUrls = { ...voiceUrls, [x.fid]: URL.createObjectURL(new Blob([wav.buffer as ArrayBuffer], { type: "audio/wav" })) };
    } catch (err) {
      onError(errText(err));
    }
  }

  // Süresi dolan sesli mesajın oynatıcı adresi bırakılır.
  $effect(() => {
    for (const fid of Object.keys(voiceUrls)) {
      if (!model.files[fid]) {
        URL.revokeObjectURL(voiceUrls[fid]!);
        const { [fid]: _, ...rest } = voiceUrls;
        voiceUrls = rest;
      }
    }
  });

  // Kişi değişirse süren kayıt iptal.
  $effect(() => {
    void contact?.peer_id;
    return () => cancelRec();
  });

  const clock = (s: number) => `${Math.floor(s / 60)}:${String(Math.floor(s % 60)).padStart(2, "0")}`;
  const voiceLen = (bytes: number) => clock(Math.max(0, (bytes - 44) / 32_000));

  // Dosya aktarımları (Faz 5.6).
  const xfers = $derived(contact ? filesOf(model, contact.peer_id) : []);
  // Mesajlar ve dosya/ses kartları tek zaman çizgisinde (gönderildikleri sırayla).
  const timeline = $derived(timelineOf(model.messages, xfers));
  let accepting = $state<Set<string>>(new Set());
  let dragOver = $state(false);

  async function attach() {
    if (!contact) return;
    try {
      await api.pickAndSendFile(contact.peer_id);
    } catch (err) {
      onError(errText(err));
    }
  }

  async function acceptX(x: Xfer) {
    accepting = new Set([...accepting, x.fid]);
    try {
      await api.acceptFile(x.peer, x.fid, x.file);
    } catch (err) {
      onError(errText(err));
      accepting = new Set([...accepting].filter((f) => f !== x.fid));
    }
  }

  async function act(f: () => Promise<unknown>) {
    try {
      await f();
    } catch (err) {
      onError(errText(err));
    }
  }

  // Sürükle-bırak: pencereye bırakılan dosyalar seçili kişiye gider.
  $effect(() => {
    const peer = contact?.peer_id;
    if (!peer) return;
    let unlisten: (() => void) | null = null;
    let dead = false;
    try {
      getCurrentWebview()
        .onDragDropEvent((e) => {
          const p = e.payload;
          if (p.type === "enter" || p.type === "over") dragOver = true;
          else if (p.type === "leave") dragOver = false;
          else if (p.type === "drop") {
            dragOver = false;
            for (const path of p.paths) act(() => api.sendFile(peer, path));
          }
        })
        .then((u) => (dead ? u() : (unlisten = u)))
        .catch(() => {});
    } catch {
      // Tauri dışında (önizleme) sürükle-bırak yok.
    }
    return () => {
      dead = true;
      unlisten?.();
    };
  });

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
      {#each timeline as t (t.key)}
        {#if t.kind === "msg"}
          {@const m = t.m}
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
          {@const x = t.x}
            {#if x.kind === "voice"}
              <li class="voice {x.incoming ? 'in' : 'out'}" class:failed={x.state === "failed"}>
                <div class="frow">
                  <span class="ficon" aria-hidden="true">🎤</span>
                  <span class="fname">Sesli mesaj · {voiceLen(x.size)}</span>
                </div>
                {#if x.state === "done"}
                  {#if voiceUrls[x.fid]}
                    <!-- svelte-ignore a11y_media_has_caption -->
                    <audio controls autoplay src={voiceUrls[x.fid]}></audio>
                  {:else}
                    <button class="ghost" onclick={() => play(x)}>▶ Dinle</button>
                  {/if}
                {:else if x.state === "failed"}
                  <span class="fsize">{x.reason}</span>
                {:else}
                  <span class="fsize">{x.incoming ? "alınıyor…" : "gönderiliyor…"}</span>
                {/if}
              </li>
            {:else}
            <li class="file {x.incoming ? 'in' : 'out'}" class:failed={x.state === "failed"}>
              <div class="frow">
                <span class="ficon" aria-hidden="true">📎</span>
                <div class="fmeta">
                  <span class="fname">{x.file}</span>
                  <span class="fsize">
                    {#if x.state === "offered"}{sizeText(x.size)} · göndermek istiyor
                    {:else if x.state === "waiting"}{sizeText(x.size)} · karşının kabulü bekleniyor
                    {:else if x.state === "active"}{sizeText(x.done)} / {sizeText(x.size)}
                    {:else if x.state === "done"}{sizeText(x.size)} · {x.incoming ? "İndirilenler'e kaydedildi" : "karşıya ulaştı ve doğrulandı"}
                    {:else}{x.reason}{/if}
                  </span>
                </div>
              </div>
              {#if x.state === "active" || (x.state === "offered" && accepting.has(x.fid))}
                <progress max={x.size} value={x.done} aria-label="Aktarım ilerlemesi"></progress>
              {/if}
              <div class="factions">
                {#if x.state === "offered" && !accepting.has(x.fid)}
                  <button onclick={() => acceptX(x)}>Kabul et</button>
                  <button class="ghost" onclick={() => act(() => api.rejectFile(x.peer, x.fid))}>Reddet</button>
                {:else if x.state === "waiting" || x.state === "active" || accepting.has(x.fid)}
                  {#if x.state !== "done" && x.state !== "failed"}
                    <button class="ghost" onclick={() => act(() => api.cancelFile(x.peer, x.fid))}>İptal</button>
                  {/if}
                {/if}
                {#if x.state === "done" && x.incoming && x.path}
                  <button class="ghost" onclick={() => act(() => api.revealFile(x.path!))}>Klasörde göster</button>
                {/if}
                {#if x.state === "done" || x.state === "failed"}
                  <button class="ghost" onclick={() => onDismissFile(x.fid)} aria-label="Kartı kapat">✕</button>
                {/if}
              </div>
            </li>
            {/if}
        {/if}
      {:else}
      <li class="none muted">
        Henüz mesaj yok. Mesajlar uçtan uca şifreli ve sunucuda tutulmaz; teslimden sonra (Ayarlar'daki süre kadar)
        iki tarafta da silinir, uygulamadan çıkınca da silinir. Karşı tarafın ekran görüntüsü almasını engellemez.
        Bir mesajı yanıtlamak için üzerine sağ tıkla ya da basılı tut. Dosya göndermek için 📎'ye bas ya da pencereye sürükle.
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

    {#if rec}
      <div class="reply-bar rec-bar" role="status">
        <span class="rec-dot" aria-hidden="true"></span>
        <div class="reply-body"><span class="who">Kaydediliyor · {clock(recSec)} / {clock(MAX_SECONDS)}</span><span class="snip">Bitince Gönder'e bas</span></div>
        <button onclick={sendRec}>Gönder</button>
        <button class="ghost" onclick={cancelRec}>İptal</button>
      </div>
    {:else if selecting}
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
    {#if dragOver}
      <div class="drop" aria-hidden="true">Bırak: {contact.name} adlı kişiye gönder</div>
    {/if}
    <form onsubmit={send}>
      <button type="button" class="ghost attach" onclick={attach} title="Dosya gönder" aria-label="Dosya gönder">📎</button>
      <button type="button" class="ghost attach" onclick={startRec} disabled={!!rec} title="Sesli mesaj kaydet" aria-label="Sesli mesaj kaydet">🎤</button>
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
  li.file { gap: 6px; min-width: 260px; }
  li.voice { gap: 6px; min-width: 240px; }
  li.voice.out { align-self: flex-end; background: var(--accent); color: #fff; }
  audio { width: 100%; height: 32px; }
  .rec-dot { width: 10px; height: 10px; border-radius: 50%; background: #ef4444; animation: blink 1s infinite; }
  @keyframes blink { 50% { opacity: 0.3; } }
  li.file.failed { opacity: 0.75; }
  .frow { display: flex; gap: 10px; align-items: center; }
  .ficon { font-size: 22px; }
  .fmeta { display: flex; flex-direction: column; min-width: 0; }
  .fname { font-weight: 600; word-break: break-all; }
  .fsize { font-size: 11px; opacity: 0.8; }
  .factions { display: flex; gap: 6px; justify-content: flex-end; }
  progress { width: 100%; height: 6px; accent-color: #fbbf24; }
  .drop {
    position: absolute; inset: 12px; z-index: 30; display: flex; align-items: center; justify-content: center;
    border: 2px dashed var(--accent); border-radius: 14px; background: rgba(15, 23, 42, 0.85); font-size: 16px; pointer-events: none;
  }
  .attach { padding: 0 10px; font-size: 16px; }
  form { display: flex; gap: 8px; padding: 12px 18px; border-top: 1px solid var(--border); background: var(--surface); }
</style>
