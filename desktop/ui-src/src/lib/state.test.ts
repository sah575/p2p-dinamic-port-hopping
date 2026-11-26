import { describe, expect, it } from "vitest";
import { apply, emptyModel, groupSafety, select, statusMark } from "./state";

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
    [m] = apply(m, { type: "message", peer: "B", name: "b", id: "1", text: "selam", at_ms: 1, ttl_s: 300, reply: null });
    [m] = apply(m, { type: "message", peer: "B", name: "b", id: "2", text: "naber", at_ms: 2, ttl_s: 300, reply: null });
    [m] = apply(m, { type: "message", peer: "A", name: "a", id: "3", text: "burada", at_ms: 3, ttl_s: 300, reply: null });
    expect(m.unread.B).toBe(2);
    expect(m.messages.map((x) => x.text)).toEqual(["burada"]);
    m = select(m, "B", []);
    expect(m.unread.B).toBeUndefined();
  });

  it("makbuz giden mesajı ✓✓ yapar", () => {
    let m = select(emptyModel(), "A", [{ id: "x", dir: "out", text: "t", at_ms: 1, status: "sent" }]);
    [m] = apply(m, { type: "delivered", peer: "A", id: "x" });
    expect(m.messages[0]!.status).toBe("delivered");
    expect(statusMark(m.messages[0]!.status)).toBe("✓✓");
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

  it("güvenlik numarası 5'li gruplar", () => {
    expect(groupSafety("1234512345123451234512345")).toEqual(["12345", "12345", "12345", "12345", "12345"]);
  });
});
