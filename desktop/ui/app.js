// Geçici deneme arayüzü (Faz 4.3): IPC sözleşmesini uçtan uca dener. Asıl arayüz 4.5'te.
// Kural: kullanıcı içeriği (mesaj, ad) yalnızca textContent ile eklenir, asla HTML olarak.
"use strict";
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const $ = (id) => document.getElementById(id);
let selected = null; // peer_id
const names = new Map();
const pathInfo = new Map(); // peer → { kind, step, port... }

function el(tag, text, cls) {
  const e = document.createElement(tag);
  if (text !== undefined) e.textContent = text;
  if (cls) e.className = cls;
  return e;
}

function log(line) {
  const li = el("li", new Date().toLocaleTimeString() + "  " + line);
  $("log").prepend(li);
  while ($("log").children.length > 300) $("log").lastChild.remove();
}

const MARK = { queued: "⏳", sent: "✓", delivered: "✓✓" };

function addMessage(m) {
  const li = el("li", m.text, m.dir === "out" ? "out" : "in");
  li.dataset.id = m.id;
  if (m.dir === "out") li.append(el("span", MARK[m.status] || "", "st"));
  $("messages").append(li);
  $("messages").scrollTop = $("messages").scrollHeight;
}

async function refreshStatus() {
  const s = await invoke("status");
  $("me").textContent = s.peer_id ? (s.nickname ? "@" + s.nickname + " · " : "") + s.peer_id : (s.error || "bağlanılıyor…");
  $("server").textContent = "sunucu: " + (s.online ? "bağlı" : "yok");
  $("server").className = "pill " + (s.online ? "on" : "off");
}

async function refreshContacts() {
  const list = await invoke("contacts");
  const ul = $("contacts");
  ul.replaceChildren();
  for (const c of list) {
    names.set(c.peer_id, c.name);
    const li = el("li");
    li.append(el("span", "", "dot" + (c.online ? " on" : "")));
    li.append(el("span", c.name));
    if (!c.verified) li.append(el("span", "doğrulanmamış", "unverified"));
    if (c.peer_id === selected) li.className = "sel";
    li.addEventListener("click", () => select(c.peer_id));
    ul.append(li);
  }
}

function renderPath() {
  const p = selected && pathInfo.get(selected);
  const box = $("path");
  if (!p) { box.textContent = "oturum yok"; box.className = "path"; return; }
  box.textContent = `${p.kind === "relay" ? "relay" : "doğrudan"} · ${p.peer_ip || ""} · adım ${p.step ?? "—"} · ${p.transport || ""} · yerel port ${p.local_port ?? "—"} → karşı port ${p.peer_port ?? "—"}`;
  box.className = "path" + (p.kind === "relay" ? " relay" : "");
}

async function select(peer) {
  selected = peer;
  $("peer-name").textContent = names.get(peer) || peer;
  for (const b of ["connect", "text", "send"]) $(b).disabled = false;
  $("messages").replaceChildren();
  for (const m of await invoke("history", { peer })) addMessage(m);
  renderPath();
  refreshContacts();
}

$("composer").addEventListener("submit", async (e) => {
  e.preventDefault();
  const text = $("text").value.trim();
  if (!text || !selected) return;
  $("text").value = "";
  try {
    const r = await invoke("send", { peer: selected, text });
    log("gönder → " + r);
  } catch (err) { log("✗ gönderilemedi: " + err); }
  await select(selected);
});

$("connect").addEventListener("click", async () => {
  if (!selected) return;
  log("bağlanılıyor: " + (names.get(selected) || selected));
  try { await invoke("connect", { peer: selected }); }
  catch (err) { log("✗ " + err); }
});

// ---- QR eşleştirme (Faz 4.4)
function openPair(which) {
  $("pair").hidden = false;
  $("pair-offer").hidden = which !== "offer";
  $("pair-join").hidden = which !== "join";
}
$("pair-close").addEventListener("click", () => { $("pair").hidden = true; });
$("qr-show").addEventListener("click", async () => {
  try {
    const o = await invoke("pair_offer");
    $("qr-img").src = o.qr_data_url; // yalnızca data:image/svg+xml (CSP img-src data:)
    $("qr-link").value = o.uri;
    $("pair-status").textContent = "Bekleniyor… (" + new Date(o.expires_ms).toLocaleTimeString() + "'e kadar)";
    openPair("offer");
  } catch (err) { log("✗ QR üretilemedi: " + err); }
});
$("qr-link").addEventListener("focus", (e) => e.target.select());
$("qr-join-open").addEventListener("click", () => { $("join-status").textContent = ""; openPair("join"); });
$("pair-join").addEventListener("submit", async (e) => {
  e.preventDefault();
  const link = $("join-link").value.trim();
  if (!link) return;
  $("join-status").textContent = "Eşleşiliyor…";
  try {
    const name = await invoke("pair_join", { link });
    $("join-status").textContent = "✓ " + name + " doğrulanmış olarak eklendi; istek gönderildi.";
    $("join-link").value = "";
    refreshContacts();
  } catch (err) { $("join-status").textContent = "✗ " + err; }
});

listen("hop://event", (ev) => {
  const e = ev.payload;
  log(JSON.stringify(e));
  switch (e.type) {
    case "online": case "server_lost": case "server_back": case "stopped":
      refreshStatus(); break;
    case "presence": case "friend_added":
      refreshContacts(); break;
    case "paired":
      $("pair-status").textContent = "✓ " + e.name + " ile eşleşildi (doğrulandı)";
      refreshContacts(); break;
    case "started":
      pathInfo.set(e.peer, { kind: e.path, peer_ip: e.peer_ip });
      renderPath(); break;
    case "step": {
      const p = pathInfo.get(e.peer) || {};
      Object.assign(p, { step: e.step, transport: e.transport, local_port: e.local_port, peer_port: e.peer_port });
      pathInfo.set(e.peer, p);
      if (e.peer === selected) renderPath();
      break;
    }
    case "relay":
      if (e.state === "active") { const p = pathInfo.get(e.peer) || {}; p.kind = "relay"; pathInfo.set(e.peer, p); renderPath(); }
      break;
    case "closed":
      pathInfo.delete(e.peer); if (e.peer === selected) renderPath(); break;
    case "message":
      if (e.peer === selected) addMessage({ id: e.id, dir: "in", text: e.text });
      break;
    case "delivered":
      if (e.peer === selected) select(selected);
      break;
  }
});

refreshStatus();
refreshContacts();
setInterval(refreshStatus, 5000);
