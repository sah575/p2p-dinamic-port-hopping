// Arayüz ↔ çekirdek sözleşmesi (crates/hop-service/src/ipc.rs ve setup.rs ile aynı biçimler;
// Android de aynı sözleşmeyi kullanır).
// Yalnızca Tauri IPC: HTTP yok.
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

export interface Status {
  configured: boolean;
  online: boolean;
  peer_id: string | null;
  nickname: string | null;
  error: string | null;
}

export interface Contact {
  name: string;
  peer_id: string;
  nickname: string | null;
  verified: boolean;
  online: boolean;
}

export type MsgStatus = "queued" | "sent" | "delivered";

export interface Reply {
  id: string;
  snippet: string;
}

/** Arşivdeki mesaj (Faz 5.4; yalnızca bu cihazda, şifreli). */
export interface ArchItem {
  peer: string;
  name: string;
  id: string;
  dir: "in" | "out";
  text: string;
  at_ms: number;
  archived_ms: number;
  reply: Reply | null;
}

export interface Msg {
  id: string;
  dir: "in" | "out";
  text: string;
  at_ms: number;
  status: MsgStatus | null;
  reply: Reply | null;
  /** Silineceği an (ms); null: teslim bekleniyor ya da süresiz (Faz 5.2). */
  expires_ms: number | null;
}

export interface PathStatus {
  step: number;
  transport: string;
  local_port: number | null;
  peer_addr: string;
  rtt_ms: number | null;
  emergency_level: number;
  peer_loss_permille: number | null;
}

export interface PairOffer {
  uri: string;
  qr_data_url: string;
  expires_ms: number;
}

export interface Setup {
  has_identity: boolean;
  has_server: boolean;
  server: string | null;
  registered: boolean | null;
  nickname: string | null;
  default_server: string;
  default_pin: string;
  running: boolean;
}

export interface Found {
  peer_id: string;
  nickname: string;
  safety_number: string;
  contact: string | null;
  verified: boolean;
  /** Sunucuda arkadaş (değilse kişi listesinde olsa da istek gerekir). */
  friend: boolean;
}

export interface Pending {
  peer_id: string;
  nickname: string | null;
  incoming: boolean;
  warning: string | null;
}

export interface Detail {
  name: string;
  peer_id: string;
  nickname: string | null;
  verified: boolean;
  source: "qr" | "server" | "pair" | "manual" | "unknown";
  safety_number: string;
}

export interface Settings {
  mode: "auto" | "udp" | "tcp";
  interval_s: number;
  /** Mesajların teslimden sonraki ömrü (dk, 1–60). */
  msg_ttl_min: number;
  notifications: boolean;
  preview: boolean;
}

export interface AppInfo {
  version: string;
  /** CI çalıştırma numarası ya da "yerel". */
  build: string;
  commit: string;
  peer_id: string | null;
  nickname: string | null;
  server: string | null;
  key_store: string | null;
  home: string;
}

/** `hop://event` olayları (ipc.rs `UiEvent`). */
export type UiEvent =
  | { type: "online"; peer_id: string; nickname: string | null }
  | { type: "server_lost"; error: string }
  | { type: "server_back" }
  | { type: "stopped"; reason: string }
  | { type: "friend_request"; peer_id: string; nickname: string | null }
  | { type: "friend_added"; name: string }
  | { type: "presence"; peer: string; name: string; online: boolean }
  | { type: "warning"; text: string }
  | { type: "delivering"; peer: string; name: string; pending: number }
  | { type: "session_up"; peer: string; name: string; incoming: boolean }
  | { type: "session_down"; peer: string; name: string }
  | { type: "connect_failed"; peer: string; name: string; error: string }
  | { type: "started"; peer: string; path: "direct" | "relay"; peer_ip: string; relay: string | null; interval_ms: number }
  | { type: "message"; peer: string; name: string; id: string; text: string; at_ms: number; ttl_s: number; reply: Reply | null; expires_ms: number | null }
  | { type: "delivered"; peer: string; id: string; expires_ms: number | null }
  | { type: "expired"; peer: string; ids: string[] }
  | { type: "file_offered"; peer: string; name: string; fid: string; file: string; size: number; kind: "file" | "voice"; ttl_s: number }
  | { type: "file_sending"; peer: string; fid: string; file: string; size: number; kind: "file" | "voice" }
  | { type: "file_progress"; peer: string; fid: string; incoming: boolean; done: number; size: number }
  | { type: "file_done"; peer: string; fid: string; incoming: boolean; file: string; path: string | null }
  | { type: "file_failed"; peer: string; fid: string; incoming: boolean; reason: string }
  | { type: "step"; peer: string; step: number; transport: string; local_port: number | null; peer_port: number }
  | { type: "silent"; peer: string; silent: boolean }
  | { type: "emergency"; peer: string; step: number; level: number }
  | { type: "relay"; peer: string; state: "requested" | "active" | "error"; detail: string | null }
  | { type: "closed"; peer: string; reason: string }
  | { type: "interval"; peer: string; interval_ms: number }
  | { type: "peer_interval"; peer: string; name: string; interval_ms: number }
  | { type: "network_changed" }
  | { type: "woke"; slept_s: number }
  | { type: "reconnecting"; peer: string; name: string; attempt: number }
  | { type: "reconnect_gave_up"; peer: string; name: string }
  | { type: "paired"; peer: string; name: string };

export const api = {
  status: () => invoke<Status>("status"),
  contacts: () => invoke<Contact[]>("contacts"),
  history: (peer: string) => invoke<Msg[]>("history", { peer }),
  /** `reply`: yanıtlanan mesaj (kimlik + metni; çekirdek 200 karaktere kısaltır). */
  send: (peer: string, text: string, reply: { id: string; text: string } | null = null) =>
    invoke<"sent" | "queued" | "delivering">("send", { peer, text, reply }),
  connect: (peer: string) => invoke<void>("connect", { peer }),
  pathStatus: (peer: string) => invoke<PathStatus | null>("path_status", { peer }),
  pairOffer: () => invoke<PairOffer>("pair_offer"),
  pairJoin: (link: string) => invoke<string>("pair_join", { link }),
  setupStatus: () => invoke<Setup>("setup_status"),
  createIdentity: () => invoke<{ peer_id: string; key_store: string }>("create_identity"),
  setServer: (addr: string, pin: string) => invoke<void>("set_server", { addr, pin }),
  register: (nickname: string, invite: string | null) =>
    invoke<string | null>("register_account", { nickname, invite }),
  start: () => invoke<void>("start"),
  find: (nickname: string) => invoke<Found | null>("find", { nickname }),
  sendRequest: (nickname: string) => invoke<{ name: string; added: boolean }>("send_request", { nickname }),
  requests: () => invoke<Pending[]>("requests"),
  respond: (peerId: string, accept: boolean) => invoke<string | null>("respond", { peerId, accept }),
  contactDetail: (peerId: string) => invoke<Detail>("contact_detail", { peerId }),
  setVerified: (peerId: string, verified: boolean) => invoke<void>("set_verified", { peerId, verified }),
  /** Sürükle-bırakla gelen dosya yolu; dönüş: aktarım kimliği. */
  sendFile: (peer: string, path: string) => invoke<string>("send_file", { peer, path }),
  /** Dosya seçme penceresi (Rust tarafında); vazgeçilirse null. */
  pickAndSendFile: (peer: string) => invoke<string | null>("pick_and_send_file", { peer }),
  /** İndirilenler'e kaydetmek üzere kabul; dönüş: kaydedilecek yol. */
  acceptFile: (peer: string, fid: string, name: string) => invoke<string>("accept_file", { peer, fid, name }),
  rejectFile: (peer: string, fid: string) => invoke<void>("reject_file", { peer, fid }),
  cancelFile: (peer: string, fid: string) => invoke<void>("cancel_file", { peer, fid }),
  revealFile: (path: string) => invoke<void>("reveal_file", { path }),
  /** Sesli mesaj (WAV, base64); dönüş: aktarım kimliği. */
  sendVoice: (peer: string, wavB64: string) => invoke<string>("send_voice", { peer, wavB64 }),
  /** Oynatmak için WAV (base64); süresi dolduysa hata. */
  readVoice: (fid: string) => invoke<string>("read_voice", { fid }),
  archiveAdd: (peer: string, ids: string[]) => invoke<number>("archive_add", { peer, ids }),
  archiveIds: (peer: string) => invoke<string[]>("archive_ids", { peer }),
  archiveList: () => invoke<ArchItem[]>("archive_list"),
  archiveRemove: (peer: string, ids: string[]) => invoke<number>("archive_remove", { peer, ids }),
  /** Dönüş: kaydedilen (küçük harfli) kullanıcı adı. */
  setNickname: (nickname: string) => invoke<string>("set_nickname", { nickname }),
  /** Hesabı sunucuda, sonra bu cihazda siler. `confirm`: kullanıcı adı (onay). Dönüş: silinen yerel dosyalar. */
  deleteAccount: (confirm: string) => invoke<string[]>("delete_account", { confirm }),
  getSettings: () => invoke<Settings>("get_settings"),
  /** Dönüş: yeni aralığın önerildiği açık oturum sayısı. */
  setSettings: (settings: Settings) => invoke<number>("set_settings", { settings }),
  appInfo: () => invoke<AppInfo>("app_info"),
};

export function onEvent(f: (e: UiEvent) => void): Promise<UnlistenFn> {
  return listen<UiEvent>("hop://event", (ev) => f(ev.payload));
}

/** Tauri hata metni (komutlar `Result<_, String>` döner). */
export function errText(e: unknown): string {
  return typeof e === "string" ? e : e instanceof Error ? e.message : String(e);
}
