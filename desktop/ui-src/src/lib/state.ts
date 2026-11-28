// Olaylardan arayüz durumu (saf fonksiyonlar; Svelte'ten bağımsız, test edilir).
import type { Msg, UiEvent } from "./api";

/** Bir kişiyle oturumun canlı yol bilgisi (bağlantı paneli). */
export interface PathInfo {
  kind: "direct" | "relay" | null;
  peerIp: string | null;
  relay: string | null;
  step: number | null;
  transport: string | null;
  localPort: number | null;
  peerPort: number | null;
  intervalMs: number | null;
  /** Son port değişimleri (en yeni sonda; en çok 12). */
  hops: { step: number; localPort: number | null; peerPort: number }[];
  silent: boolean;
  emergency: number;
  reconnecting: number | null;
}

export function emptyPath(): PathInfo {
  return {
    kind: null, peerIp: null, relay: null, step: null, transport: null, localPort: null,
    peerPort: null, intervalMs: null, hops: [], silent: false, emergency: 0, reconnecting: null,
  };
}

/** Bir dosya aktarımı (Faz 5.6). */
export interface Xfer {
  fid: string;
  peer: string;
  file: string;
  size: number;
  done: number;
  incoming: boolean;
  kind: "file" | "voice";
  /** offered: kabul bekliyor (gelen) · waiting: karşının kabulü bekleniyor · active · done · failed */
  state: "offered" | "waiting" | "active" | "done" | "failed";
  path: string | null;
  reason: string | null;
  /** Arayüzde sıralama için. */
  at_ms: number;
}

export interface Model {
  /** peer → yol (yalnızca açık oturumlar). */
  paths: Record<string, PathInfo>;
  /** peer → okunmamış mesaj sayısı. */
  unread: Record<string, number>;
  /** peer → çevrimiçi. */
  online: Record<string, boolean>;
  /** Seçili kişinin mesajları. */
  messages: Msg[];
  selected: string | null;
  serverOnline: boolean;
  /** Gelen arkadaşlık isteği sayısı (rozet). */
  incomingRequests: number;
  /** fid → aktarım. */
  files: Record<string, Xfer>;
}

export function emptyModel(): Model {
  return { paths: {}, unread: {}, online: {}, messages: [], selected: null, serverOnline: false, incomingRequests: 0, files: {} };
}

const MAX_HOPS = 12;

/** Olayı modele uygular (yeni nesne döner). Arayüzde bildirim/tazeleme gereken olaylar için
 *  ikinci değer: ne yapılmalı. */
export function apply(m: Model, e: UiEvent): [Model, Effect | null] {
  const n: Model = { ...m, paths: { ...m.paths }, unread: { ...m.unread }, online: { ...m.online }, files: { ...m.files } };
  const xfer = (fid: string, patch: Partial<Xfer>) => {
    const x = n.files[fid];
    if (x) n.files[fid] = { ...x, ...patch };
  };
  const path = (peer: string): PathInfo => (n.paths[peer] = { ...(n.paths[peer] ?? emptyPath()) });
  switch (e.type) {
    case "online":
    case "server_back":
      n.serverOnline = true;
      return [n, { kind: "refresh_contacts" }];
    case "server_lost":
    case "stopped":
      n.serverOnline = false;
      return [n, null];
    case "presence":
      n.online[e.peer] = e.online;
      return [n, null];
    case "friend_request":
      n.incomingRequests = m.incomingRequests + 1;
      return [n, { kind: "toast", text: `${e.nickname ? "@" + e.nickname : e.peer_id} arkadaşlık isteği gönderdi` }];
    case "friend_added":
      return [n, { kind: "refresh_contacts" }];
    case "paired":
      return [n, { kind: "refresh_contacts", toast: `✓ ${e.name} ile QR eşleşmesi tamam` }];
    case "started": {
      const p = path(e.peer);
      p.kind = e.path; p.peerIp = e.peer_ip; p.relay = e.relay; p.intervalMs = e.interval_ms;
      p.silent = false; p.reconnecting = null;
      return [n, null];
    }
    case "step": {
      const p = path(e.peer);
      p.step = e.step; p.transport = e.transport; p.localPort = e.local_port; p.peerPort = e.peer_port;
      p.hops = [...p.hops, { step: e.step, localPort: e.local_port, peerPort: e.peer_port }].slice(-MAX_HOPS);
      p.emergency = 0;
      return [n, null];
    }
    case "silent":
      path(e.peer).silent = e.silent;
      return [n, null];
    case "emergency":
      path(e.peer).emergency = e.level;
      return [n, null];
    case "relay":
      if (e.state === "active") {
        const p = path(e.peer);
        p.kind = "relay"; p.relay = e.detail;
      }
      return [n, null];
    case "interval":
      path(e.peer).intervalMs = e.interval_ms;
      return [n, null];
    case "peer_interval":
      return [n, { kind: "toast", text: `${e.name} port değiştirme aralığını ${e.interval_ms / 1000} sn yaptı (birkaç adım sonra geçerli)` }];
    case "reconnecting":
      path(e.peer).reconnecting = e.attempt;
      return [n, null];
    case "closed":
      // Oturum kapandı; yeniden bağlanılıyorsa panel "yeniden bağlanılıyor" gösterir.
      if (n.paths[e.peer]?.reconnecting == null) delete n.paths[e.peer];
      return [n, null];
    case "session_up":
      path(e.peer).reconnecting = null;
      return [n, null];
    case "message":
      if (e.peer === m.selected) {
        n.messages = [
          ...m.messages,
          { id: e.id, dir: "in", text: e.text, at_ms: e.at_ms, status: null, reply: e.reply, expires_ms: e.expires_ms },
        ];
      } else {
        n.unread[e.peer] = (m.unread[e.peer] ?? 0) + 1;
      }
      return [n, null];
    case "delivered":
      if (e.peer === m.selected) {
        n.messages = m.messages.map((x) =>
          x.id === e.id && x.dir === "out" ? { ...x, status: "delivered", expires_ms: e.expires_ms } : x,
        );
      }
      return [n, null];
    case "expired":
      // Süresi dolan mesajlar (ve sesli mesajlar) iki tarafta da silindi (Faz 5.2, 5.7).
      for (const id of e.ids) delete n.files[id];
      if (e.peer === m.selected) {
        const gone = new Set(e.ids);
        n.messages = m.messages.filter((x) => !gone.has(x.id));
      }
      return [n, null];
    case "file_offered": {
      // Sesli mesajı düğüm kendiliğinden alır: kabul sorulmaz.
      const voice = e.kind === "voice";
      n.files[e.fid] = {
        fid: e.fid, peer: e.peer, file: e.file, size: e.size, done: 0, incoming: true, kind: e.kind,
        state: voice ? "active" : "offered", path: null, reason: null, at_ms: Date.now(),
      };
      if (e.peer !== m.selected) n.unread[e.peer] = (m.unread[e.peer] ?? 0) + 1;
      if (voice) return [n, e.peer === m.selected ? null : { kind: "toast", text: `🎤 ${e.name} sesli mesaj gönderdi` }];
      return [n, { kind: "toast", text: `📎 ${e.name} dosya göndermek istiyor: ${e.file} (${sizeText(e.size)})` }];
    }
    case "file_sending":
      n.files[e.fid] = {
        fid: e.fid, peer: e.peer, file: e.file, size: e.size, done: 0, incoming: false, kind: e.kind,
        state: "waiting", path: null, reason: null, at_ms: Date.now(),
      };
      return [n, null];
    case "file_progress":
      xfer(e.fid, { done: e.done, state: "active" });
      return [n, null];
    case "file_done":
      xfer(e.fid, { done: n.files[e.fid]?.size ?? 0, state: "done", path: e.path });
      return [
        n,
        e.incoming && n.files[e.fid]?.kind !== "voice" ? { kind: "toast", text: `✓ ${e.file} İndirilenler'e kaydedildi` } : null,
      ];
    case "file_failed":
      xfer(e.fid, { state: "failed", reason: e.reason });
      return [n, null];
    case "reconnect_gave_up":
      return [n, { kind: "toast", text: `${e.name} ile bağlantı kurulamadı; mesajlar kuyrukta` }];
    case "connect_failed":
      return [n, { kind: "toast", text: `${e.name}: bağlantı kurulamadı` }];
    case "warning":
      return [n, { kind: "toast", text: e.text }];
    default:
      return [n, null];
  }
}

export type Effect =
  | { kind: "refresh_contacts"; toast?: string }
  | { kind: "toast"; text: string };

/** Kişi seçilince: geçmiş yüklenir, okunmamış sıfırlanır. */
export function select(m: Model, peer: string, history: Msg[]): Model {
  const unread = { ...m.unread };
  delete unread[peer];
  return { ...m, selected: peer, messages: history, unread };
}

/** 25 haneli güvenlik numarasını 5'li gruplara böler. */
export function groupSafety(n: string): string[] {
  const d = n.replace(/\s+/g, "");
  const out: string[] = [];
  for (let i = 0; i < d.length; i += 5) out.push(d.slice(i, i + 5));
  return out;
}

/** Çekirdekteki alıntı sınırı (`hop_core::app::MAX_SNIPPET_CHARS`). */
export const MAX_SNIPPET_CHARS = 200;

/** Alıntı önizlemesi: çekirdekle aynı kısaltma (karakter sınırı, sonda `…`). */
export function snippetOf(text: string): string {
  const chars = [...text];
  return chars.length > MAX_SNIPPET_CHARS ? chars.slice(0, MAX_SNIPPET_CHARS - 1).join("") + "…" : text;
}

/** Alıntının sahibi: mesaj hâlâ listedeyse "Sen" ya da kişinin adı; silinmişse null. */
export function quoteAuthor(replyId: string, messages: Msg[], contactName: string): string | null {
  const q = messages.find((x) => x.id === replyId);
  return q ? (q.dir === "out" ? "Sen" : contactName) : null;
}

/** Okunur boyut ("1.5 MB"). */
export function sizeText(n: number): string {
  const u = ["B", "KB", "MB", "GB"];
  let v = n;
  let i = 0;
  while (v >= 1024 && i < u.length - 1) {
    v /= 1024;
    i++;
  }
  return i === 0 ? `${n} B` : `${v.toFixed(1)} ${u[i]}`;
}

/** Bir kişinin aktarımları (eskiden yeniye). */
export function filesOf(m: Model, peer: string): Xfer[] {
  return Object.values(m.files)
    .filter((x) => x.peer === peer)
    .sort((a, b) => a.at_ms - b.at_ms);
}

export type TimelineItem =
  | { kind: "msg"; key: string; at: number; m: Msg }
  | { kind: "xfer"; key: string; at: number; x: Xfer };

/** Mesajlar ve aktarımlar, zamana göre tek liste (eşit zamanda mesaj önce; kararlı). */
export function timelineOf(messages: Msg[], xfers: Xfer[]): TimelineItem[] {
  const items: TimelineItem[] = [
    ...messages.map((m) => ({ kind: "msg" as const, key: "m" + m.id + m.dir, at: m.at_ms, m })),
    ...xfers.map((x) => ({ kind: "xfer" as const, key: "x" + x.fid, at: x.at_ms, x })),
  ];
  return items
    .map((it, i) => ({ it, i }))
    .sort((a, b) => a.it.at - b.it.at || a.i - b.i)
    .map(({ it }) => it);
}

/** Kartı kapat (bitmiş ya da başarısız aktarım). */
export function dismissFile(m: Model, fid: string): Model {
  const files = { ...m.files };
  delete files[fid];
  return { ...m, files };
}

/** Silinmesine kalan süre ("4 dk", "35 sn"); süresizse boş. */
export function remainingText(expiresMs: number | null, nowMs: number): string {
  if (expiresMs == null) return "";
  const s = Math.max(0, Math.ceil((expiresMs - nowMs) / 1000));
  return s >= 60 ? `${Math.ceil(s / 60)} dk` : `${s} sn`;
}

export function statusMark(s: Msg["status"]): string {
  return s === "delivered" ? "✓✓" : s === "sent" ? "✓" : s === "queued" ? "⏳" : "";
}

/**
 * Hesap silme onayı: yazılan ad beklenenle aynı mı (`@` ve boşluklar atılır, büyük/küçük
 * harf fark etmez; çekirdekteki `account::delete_confirmed` ile aynı kural).
 */
export function deleteConfirmed(typed: string, expected: string | null): boolean {
  const norm = (s: string) => s.trim().replace(/^@+/, "").toLowerCase();
  const e = norm(expected ?? "");
  return e !== "" && norm(typed) === e;
}

export function timeText(ms: number): string {
  const d = new Date(ms);
  return d.toLocaleTimeString("tr-TR", { hour: "2-digit", minute: "2-digit" });
}
