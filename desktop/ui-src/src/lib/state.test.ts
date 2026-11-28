import { describe, expect, it } from "vitest";
import {
  apply,
  deleteConfirmed,
  dismissFile,
  emptyModel,
  filesOf,
  groupSafety,
  quoteAuthor,
  remainingText,
  select,
  sizeText,
  snippetOf,
  statusMark,
  timelineOf,
} from "./state";

describe("olaylardan model", () => {
  it("port değişimlerini panel için tutar (en çok 12)", () => {
    let m = emptyModel();
    [m] = apply(m, { type: "started", peer: "P", path: "direct", peer_ip: "2a00::1", relay: null, interval_ms: 3000 });
    for (let i = 1; i <= 15; i++) {
      [m] = apply(m, { type: "step", peer: "P", step: i, transport: "udp", local_port: 40000 + i, peer_port: 41000 + i });
    }
    const p = m.paths.P!;
    expect(p.kind).toBe("direct");
    expect(p.step).toBe(15);
    expect(p.localPort).toBe(40015);
    expect(p.hops.length).toBe(12);
    expect(p.hops[0]!.step).toBe(4);
  });

  it("relay'e geçiş ve yeniden bağlanma", () => {
    let m = emptyModel();
    [m] = apply(m, { type: "started", peer: "P", path: "direct", peer_ip: "1.2.3.4", relay: null, interval_ms: 3000 });
    [m] = apply(m, { type: "relay", peer: "P", state: "active", detail: "188.132.198.43:3478" });
    expect(m.paths.P!.kind).toBe("relay");
    [m] = apply(m, { type: "reconnecting", peer: "P", name: "ali", attempt: 1 });
    [m] = apply(m, { type: "closed", peer: "P", reason: "idle_timeout" });
    expect(m.paths.P!.reconnecting).toBe(1); // panel "yeniden bağlanılıyor" gösterir
    [m] = apply(m, { type: "session_up", peer: "P", name: "ali", incoming: false });
    expect(m.paths.P!.reconnecting).toBeNull();
    [m] = apply(m, { type: "closed", peer: "P", reason: "remote" });
    expect(m.paths.P).toBeUndefined();
  });

  it("aralık değişimi panele yansır; karşı değiştirince bildirim", () => {
    let m = emptyModel();
    [m] = apply(m, { type: "started", peer: "P", path: "direct", peer_ip: "1.2.3.4", relay: null, interval_ms: 10000 });
    const [m2, fx] = apply(m, { type: "peer_interval", peer: "P", name: "ali", interval_ms: 15000 });
    expect(fx).toEqual({ kind: "toast", text: expect.stringContaining("ali port değiştirme aralığını 15 sn") });
    expect(m2.paths.P!.intervalMs).toBe(10000); // henüz uygulanmadı
    [m] = apply(m2, { type: "interval", peer: "P", interval_ms: 15000 });
    expect(m.paths.P!.intervalMs).toBe(15000);
  });

  it("seçili olmayan kişinin mesajı okunmamış sayılır; seçince sıfırlanır", () => {
    let m = emptyModel();
    m = select(m, "A", []);
    [m] = apply(m, { type: "message", peer: "B", name: "b", id: "1", text: "selam", at_ms: 1, ttl_s: 300, reply: null, expires_ms: null });
    [m] = apply(m, { type: "message", peer: "B", name: "b", id: "2", text: "naber", at_ms: 2, ttl_s: 300, reply: null, expires_ms: null });
    [m] = apply(m, { type: "message", peer: "A", name: "a", id: "3", text: "burada", at_ms: 3, ttl_s: 300, reply: null, expires_ms: null });
    expect(m.unread.B).toBe(2);
    expect(m.messages.map((x) => x.text)).toEqual(["burada"]);
    m = select(m, "B", []);
    expect(m.unread.B).toBeUndefined();
  });

  it("makbuz giden mesajı ✓✓ yapar", () => {
    let m = select(emptyModel(), "A", [
      { id: "x", dir: "out", text: "t", at_ms: 1, status: "sent", reply: null, expires_ms: null },
    ]);
    [m] = apply(m, { type: "delivered", peer: "A", id: "x", expires_ms: 301_000 });
    expect(m.messages[0]!.status).toBe("delivered");
    expect(m.messages[0]!.expires_ms).toBe(301_000);
    expect(statusMark(m.messages[0]!.status)).toBe("✓✓");
  });

  it("yanıt: alıntı kısaltma çekirdekle aynı; alıntının sahibi", () => {
    expect(snippetOf("kısa")).toBe("kısa");
    const long = "ğ".repeat(250);
    const s = snippetOf(long);
    expect([...s].length).toBe(200);
    expect(s.endsWith("…")).toBe(true);
    expect([...snippetOf("👋".repeat(201))].length).toBe(200); // emoji bölünmez
    const msgs = [
      { id: "a", dir: "out" as const, text: "benden", at_ms: 1, status: null, reply: null, expires_ms: null },
      { id: "b", dir: "in" as const, text: "ondan", at_ms: 2, status: null, reply: null, expires_ms: null },
    ];
    expect(quoteAuthor("a", msgs, "ali")).toBe("Sen");
    expect(quoteAuthor("b", msgs, "ali")).toBe("ali");
    expect(quoteAuthor("silindi", msgs, "ali")).toBeNull();
  });

  it("dosya aktarımı: teklif → ilerleme → bitti; ret/başarısız; kart kapatma", () => {
    let m = select(emptyModel(), "A", []);
    let fx;
    [m, fx] = apply(m, { type: "file_offered", peer: "B", name: "bora", fid: "f1", file: "rapor.pdf", size: 2048, kind: "file", ttl_s: 300 });
    expect(fx).toEqual({ kind: "toast", text: expect.stringContaining("bora dosya göndermek istiyor: rapor.pdf (2.0 KB)") });
    expect(m.unread.B).toBe(1);
    expect(m.files.f1!.state).toBe("offered");
    [m] = apply(m, { type: "file_progress", peer: "B", fid: "f1", incoming: true, done: 1024, size: 2048 });
    expect(m.files.f1!.state).toBe("active");
    expect(m.files.f1!.done).toBe(1024);
    [m, fx] = apply(m, { type: "file_done", peer: "B", fid: "f1", incoming: true, file: "rapor.pdf", path: "/d/rapor.pdf" });
    expect(m.files.f1!).toMatchObject({ state: "done", done: 2048, path: "/d/rapor.pdf" });
    expect(fx).toEqual({ kind: "toast", text: "✓ rapor.pdf İndirilenler'e kaydedildi" });
    [m] = apply(m, { type: "file_sending", peer: "B", fid: "f2", file: "x.zip", size: 10, kind: "file" });
    expect(m.files.f2!.state).toBe("waiting");
    [m] = apply(m, { type: "file_failed", peer: "B", fid: "f2", incoming: false, reason: "karşı taraf reddetti" });
    expect(m.files.f2!).toMatchObject({ state: "failed", reason: "karşı taraf reddetti" });
    expect(filesOf(m, "B").map((x) => x.fid)).toEqual(["f1", "f2"]);
    expect(filesOf(m, "A")).toEqual([]);
    // Bilinmeyen aktarımın ilerlemesi yok sayılır.
    [m] = apply(m, { type: "file_progress", peer: "B", fid: "yok", incoming: true, done: 1, size: 2 });
    expect(m.files.yok).toBeUndefined();
    m = dismissFile(m, "f1");
    expect(Object.keys(m.files)).toEqual(["f2"]);
    expect(sizeText(500)).toBe("500 B");
    expect(sizeText(25_000_000)).toBe("23.8 MB");
  });

  it("sesli mesaj: kabul sorulmaz, süresi dolunca kart kalkar", () => {
    let m = select(emptyModel(), "A", []);
    let fx;
    [m, fx] = apply(m, { type: "file_offered", peer: "A", name: "ali", fid: "v1", file: "ses.wav", size: 9000, kind: "voice", ttl_s: 300 });
    expect(m.files.v1!.state).toBe("active");
    expect(fx).toBeNull(); // açık sohbet: bildirim yok
    [m, fx] = apply(m, { type: "file_offered", peer: "B", name: "bora", fid: "v2", file: "ses.wav", size: 9000, kind: "voice", ttl_s: 300 });
    expect(fx).toEqual({ kind: "toast", text: "🎤 bora sesli mesaj gönderdi" });
    [m, fx] = apply(m, { type: "file_done", peer: "A", fid: "v1", incoming: true, file: "ses.wav", path: "/h/voice/in.wav" });
    expect(fx).toBeNull();
    [m] = apply(m, { type: "expired", peer: "A", ids: ["v1"] });
    expect(m.files.v1).toBeUndefined();
    expect(m.files.v2).toBeDefined();
  });

  it("mesajlar ve dosya/ses kartları tek zaman çizgisinde, sırayla", () => {
    const msg = (id: string, at: number) => ({ id, dir: "in" as const, text: id, at_ms: at, status: null, reply: null, expires_ms: null });
    const xf = (fid: string, at: number) => ({
      fid, peer: "A", file: fid, size: 1, done: 0, incoming: true, kind: "file" as const,
      state: "done" as const, path: null, reason: null, at_ms: at,
    });
    // Dosya, sonradan yazılan mesajların ÜSTÜNDE kalmalı (gerçek denemede en altta görünüyordu).
    const t = timelineOf([msg("eski", 10), msg("uyku1", 300), msg("uyku2", 400)], [xf("dosya", 100), xf("ses", 200)]);
    expect(t.map((i) => (i.kind === "msg" ? i.m.id : i.x.fid))).toEqual(["eski", "dosya", "ses", "uyku1", "uyku2"]);
    // Eşit zamanda mesaj önce; anahtarlar tekil.
    const e = timelineOf([msg("m", 5)], [xf("f", 5)]);
    expect(e.map((i) => i.kind)).toEqual(["msg", "xfer"]);
    expect(new Set(t.map((i) => i.key)).size).toBe(t.length);
  });

  it("süresi dolan mesajlar listeden kalkar; kalan süre metni", () => {
    const msg = (id: string) => ({ id, dir: "in" as const, text: id, at_ms: 1, status: null, reply: null, expires_ms: 5000 });
    let m = select(emptyModel(), "A", [msg("a"), msg("b"), msg("c")]);
    [m] = apply(m, { type: "expired", peer: "B", ids: ["a"] });
    expect(m.messages.length).toBe(3); // başka kişinin
    [m] = apply(m, { type: "expired", peer: "A", ids: ["a", "c"] });
    expect(m.messages.map((x) => x.id)).toEqual(["b"]);
    expect(remainingText(null, 0)).toBe("");
    expect(remainingText(300_000, 0)).toBe("5 dk");
    expect(remainingText(61_000, 0)).toBe("2 dk");
    expect(remainingText(35_000, 0)).toBe("35 sn");
    expect(remainingText(1_000, 9_000)).toBe("0 sn");
  });

  it("eşleşme ve istekler arayüze iş çıkarır", () => {
    let m = emptyModel();
    let eff;
    [m, eff] = apply(m, { type: "friend_request", peer_id: "X", nickname: "zeynep" });
    expect(m.incomingRequests).toBe(1);
    expect(eff).toEqual({ kind: "toast", text: "@zeynep arkadaşlık isteği gönderdi" });
    [m, eff] = apply(m, { type: "paired", peer: "Y", name: "yusuf" });
    expect(eff?.kind).toBe("refresh_contacts");
  });

  it("hesap silme onayı kullanıcı adının aynısını ister", () => {
    expect(deleteConfirmed("ali", "ali")).toBe(true);
    expect(deleteConfirmed("  @ALI ", "ali")).toBe(true);
    expect(deleteConfirmed("al", "ali")).toBe(false);
    expect(deleteConfirmed("ali2", "ali")).toBe(false);
    expect(deleteConfirmed("", "")).toBe(false);
    expect(deleteConfirmed("x", null)).toBe(false);
  });

  it("güvenlik numarası 5'li gruplar", () => {
    expect(groupSafety("1234512345123451234512345")).toEqual(["12345", "12345", "12345", "12345", "12345"]);
  });
});
