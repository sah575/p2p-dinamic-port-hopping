# Yol Haritası Panosu

Projenin neresinde olduğumuzu gösteren pano. Canlı pano: **[GitHub Projects — Hop v2 Yol Haritası](https://github.com/users/sah575/projects/2)** (issue #1–#36).
GitHub panosu `scripts/create-github-board.sh` ile aynı görevlerden oluşturulur. Bu dosya ve
script birlikte güncellenmeli.

Son güncelleme: 2026-11-23 (Faz 1 tamamlandı) · Spec: [protocol-v2.md](protocol-v2.md) · Bölüm numaraları (§) spec'e aittir.

## Özet

| Faz | Kapsam | Durum |
|---|---|---|
| **Faz 1** — Çekirdek ve LAN | Kriptografi, paket formatı, güvenilir kanal, LAN'da CLI | ✅ Tamamlandı: tüm görevler iki gerçek makinede doğrulandı |
| **Faz 2** — Sunucu | Rendezvous + coturn, arkadaşlık, sunucu üzerinden oturum, çevrimdışı kuyruk | ✅ Tamamlandı (2.1–2.12); QR eşleştirme (#26) Faz 4'e taşındı |
| **Faz 3** — WAN | STUN, NAT tespiti, hole punching, relay | ✅ Bitti (3.1–3.10) |
| **Faz 4** — Masaüstü | Tauri 2 uygulaması | ✅ Tamamlandı (4.1–4.7, 2026-11-28) |
| **Faz 5** — Mesajlaşma özellikleri | Süreli (kalıcı olmayan) mesajlar + yerel arşiv, mesaja yanıt, P2P dosya aktarımı (sunucuda durmaz), sesli mesaj — [FAZ5-PLAN.md](FAZ5-PLAN.md) | ✅ Tamamlandı (5.1–5.8, 2026-11-28) |
| **Faz 6** — Android | Yerli Kotlin + Compose arayüz, Rust çekirdeği UniFFI ile; arka plan servisi, FCM ile uyandırma; iOS opsiyonel — [FAZ6-PLAN.md](FAZ6-PLAN.md) | ✅ Tamamlandı (6.1–6.7, 2026-11-29); uygulama adı **hop4z**, sürüm `android-v0.1.0` |
| **Faz 7** — Sesli arama | Gerçek zamanlı ses (datagram kanalı, Opus), masaüstü + Android | ⚪ Android'den sonra |

---

## ✅ Tamamlandı

| # | Görev | Spec | Kanıt |
|---|---|---|---|
| 1 | Protokol v2 tasarım dokümanı | tümü | `docs/protocol-v2.md` |
| 2 | Rust workspace iskeleti + GitHub Actions CI | — | `Cargo.toml`, `.github/workflows/ci.yml` |
| 3 | Port / rol / protokol çizelgesi | §10.1 | `hop-core/src/schedule.rs`, Python test vektörleri |
| 4 | Cihaz kimliği, DeviceCert, PeerId | §4.1 | `hop-core/src/identity.rs` |
| 5 | Noise IK/XX el sıkışması, SAS, şifreli sinyal kanalı | §6.2 | `hop-core/src/handshake.rs` |
| 6 | Oturum sırrı ve adım anahtar zinciri | §6.3 | `hop-core/src/keys.rs`, Python HKDF vektörleri |
| 7 | Oturum parametreleri ve simetrik müzakere | §6.5 | `hop-core/src/config.rs` |
| 8 | Paket formatı, ChaCha20-Poly1305, replay penceresi, TCP çerçeveleme | §8 | `hop-core/src/packet.rs`, `frame.rs` |
| 9 | Güvenilir mesaj kanalı (ARQ, RTO, parçalama, sıralı teslim) | §9 | `hop-core/src/arq.rs`, kayıplı ağ testleri |
| 10 | Oturum durum makinesi, make-before-break hopping (UDP) | §10 (LAN) | `hop-core/src/session.rs` |
| 11 | LAN el sıkışması + tokio sürücüsü + `hop` CLI | §6.4 | `hop-net`, `hop-cli`, localhost uçtan uca test |
| 12 | Mac ↔ Linux gerçek LAN testi | §18 | İki rolde 4 ve 7 hop, tüm mesajlar sıralı; sonuçlar #12'de |
| 13 | Kontrol kanalı mesajları + adım başı PATH_STATS alışverişi | §8.2 | `hop-core/src/control.rs`; `/status`'ta karşı tarafın ölçümü; Mac ↔ Linux doğrulandı |
| 14 | TCP taşıma (doğrudan yol), geç hop, düzgün TCP kapanışı | §11.1, §10.2 | `--mode tcp`; lider dinler; Mac ↔ Linux 5 hop doğrulandı; 60 ardışık e2e çalıştırma hatasız |
| 15 | AUTO kararı: ölçüm penceresi, lider duyurusu, yansıtma, süre aşımında UDP | §11 | `hop-core/src/auto.rs`; simülasyonda anlaşma/süre aşımı/tıkanıklık testleri; Mac ↔ Linux 9 adımda iki taraf aynı |
| 16 | Koordineli acil durum geçişi (LAN): pasif acil port, benimseme, seviye 2 | §12 | Simülasyonda iki yönlü/tek yönlü engel ve seviye 2; Mac ↔ Linux gerçek ağda engellenen adımlarda mesaj kaybı yok |
| 17 | Çalışırken config değişikliği (`/mode`, `/set port-range`) | §13 | Öneri/kabul, etkin adımda iki tarafta aynı anda uygulama, geç kabulde yakalama; Mac ↔ Linux'ta port aralığı ve UDP → TCP canlı değişti |
| 18 | PING/PONG ile sürekli saat düzeltmesi | §7 | Oturum saatli PING/PONG, EWMA, B tarafında ±50 ms yumuşak düzeltme; 400 ms + 500 ppm kaymada sınırlar ±25 ms; Mac ↔ Linux 0–6 ms |
| 19 | `hop pair`: Noise XX + 6 haneli SAS ile eşleştirme | §4.2 | İki onayla kayıt, tek ret iki tarafta iptal; Mac ↔ Linux'ta eşleşme, ret ve sonrasında oturum doğrulandı |
| 20 | Kesintisiz anahtar yenileme (DH ratchet) | §6.3 | Oturum içi X25519, n+4'te geçiş, ACK kaybında iptal ve yeniden deneme; Python vektörleri; Mac ↔ Linux'ta 3 yenileme iki tarafta aynı adımda |
| 21 | Benchmark: v1 Python ↔ v2 Rust | §18 | [`docs/BENCHMARK.md`](BENCHMARK.md): v2 her senaryoda %100 teslim, ortanca RTT ~0.2 ms (v1: 264 ms – 3.6 sn), 6–10× az bellek |
| 22 | Fuzzing: 8 hedef (paket, frame, kontrol, hello, kimlik, TCP, ARQ, şifreli oturum) | §18 | [`docs/FUZZING.md`](FUZZING.md): ~95 milyon girdi, hata yok |
| 23 | Kimliği OS anahtar zincirinde saklama | §16 | macOS Keychain ve Linux Secret Service'te gerçek deneme; anahtar zinciri yoksa dosyaya geri düşüş; `hop key-store` ile taşıma |

## 🔵 Devam ediyor

_(şu an yok)_

## 🟢 Sıradaki

Faz 1 tamamlandı. Şu an: **Faz 2 — Sunucu** — ayrıntılı plan: [FAZ2-PLAN.md](FAZ2-PLAN.md).

- ✅ **2.2 (#40)** hop-server iskeleti: TLS 1.3 (kendinden imzalı sertifika, istemcide parmak izi sabitleme), WebSocket `/v1`, Ed25519 meydan okumalı kimlik doğrulama (imza sunucu parmak izine bağlı), SQLite (WAL, şema sürümü), tek kullanımlık süreli davet kodları, oran sınırı ve zaman aşımları. Yeni `hop-proto` crate'i (ortak mesajlar, TLS, istemci bağlantısı). 7 uçtan uca test; Linux'ta sunucu ↔ Mac bağlantısı denendi.
- ✅ **2.10 (#37)** Çevrimdışı kuyruk: kimlikli uygulama mesajları ve makbuzlar, ⏳ ✓ ✓✓, kişi başına giden/gelen kutusu (0600), tekrar gönderimde çift kayıt yok, `hop send` / `outbox` / `inbox`, `hop online` sürekli çalışır ve çevrimiçi olan arkadaşa kuyruğu kendiliğinden teslim eder. Mac ↔ Kali VDS üzerinden doğrulandı.
- ✅ **2.12 (#48)** hop-server VDS'de systemd servisi (443, kapalı kayıt, TURN), CI'da Linux ikilisi, günlük yedek, tekrar çalıştırılabilir kurulum. Mac'ten tam akış ve TURN zinciri doğrulandı; 3 hata bulunup düzeltildi. Mac ↔ Kali VDS üzerinden: IPv6 (RTT 6 ms) ve LAN (RTT 14 ms) yolları.
- ✅ **2.11 (#25)** coturn VDS'de: REST kimlik bilgileri, relay 49160–49200/udp, özel ağlara relay yasağı, kotalar, UFW. Dışarıdan STUN/TURN doğrulaması; ilk ayardaki IPv6 red kuralının tüm IPv4'ü engellediği bulunup düzeltildi.
- ✅ **2.9 (#47)** Sunucu CLI'si: `hop server set/show`, `register`, `find`, `request`, `requests`, `accept`, `reject`, `friends`, `online`, `connect <ad>` (sunucu üzerinden). Gerçek `hop` ikilisiyle 2 uçtan uca test; Mac ↔ Kali'de tam akış, IPv6 üzerinden sohbet.
- ✅ **2.8 (#46)** Anahtar güveni: 25 haneli güvenlik numarası (bağımsız doğrulanmış test vektörü), kişi kaydında kaynak / doğrulandı / nickname, TOFU sabitleme ve anahtar değişiminde ret + uyarı, `hop verify`, `hop remove`, `hop contacts` ✓ gösterimi; `hop pair` kişileri doğrulanmış sayılır.
- ✅ **2.7 (#45)** Sunucu üzerinden oturum kurma: Noise IK sinyal üzerinden, şifreli aday değişimi (yerel IPv4 + global IPv6), ayrı anahtarlı PROBE/PROBE_ACK, öncelikli yol seçimi ve aile uyumu, adım 0 zamanlaması. 5 test + iki makinede gerçek deneme: IPv6 yolu, kurulum 61 ms, RTT 7–10 ms.
- ✅ **2.6 (#44)** `hop-net` sinyal istemcisi: WSS + parmak izi sabitleme, kimlik doğrulama, istek/cevap eşleştirme, olay akışı, ping, artan beklemeyle yeniden bağlanma, ikinci cihazda durma. 7 test (kesilebilir TCP vekiliyle kopma) + gerçek ağ: Linux sunucu ↔ Mac istemci, 4 KiB sinyal 33 ms, sunucu yeniden başlatılınca ~10 sn'de geri bağlanma.
- ✅ **2.5 (#43)** Varlık (yalnızca arkadaşlara), arkadaşlar arası sinyal aktarımı (≤ 4 KiB, içerik okunmaz), coturn REST TURN kimlik bilgisi (OpenSSL test vektörü; `hop-server run --turn-url …`, `hop-server turn-secret`). 3 yeni uçtan uca test.
- ✅ **2.4 (#42)** Arkadaşlık: istek / kabul / ret / liste, çevrimiçi karşı tarafa anlık bildirim (bellekte çevrimiçi kaydı), karşılıklı istekte otomatik kabul, ret sessiz, en fazla 50 bekleyen istek, saatte 20 istek, aynı hesabın ikinci girişi eskisini kapatır. 6 yeni uçtan uca test.
- ✅ **2.3 (#41)** Nickname dizini: `[a-z0-9_]{3,20}` kuralları (ayrılmış adlar, Unicode taklidine kapalı), kayıtta ya da sonradan atama, eski adın 30 gün bekletilmesi (şema v2 + v1'den geçiş), `lookup` (dakikada 30). 5 yeni uçtan uca test.
- ✅ **2.1 (#39)** VDS güvenliği: SSH sadece anahtarla, fail2ban, güncellemeler + yeniden başlatma. Ayrıntı: [FAZ2-PLAN.md §9](FAZ2-PLAN.md).


## ⚪ Planlanan

### Faz 2 — Sunucu
| # | Görev | Spec |
|---|---|---|
| 24 | ✅ Rendezvous sunucusu (2.2–2.5'te yapıldı) | §6.1 |
| 25 | ✅ coturn kurulumu (2.11; systemd, TLS'siz) | §5, §6.1 |
| 26 | QR kod ile eşleştirme → Faz 4 (arayüz) | §4.2 |
| 37 | ✅ Çevrimdışı mesaj kuyruğu ve teslim durumları (2.10) | §9 |

### Faz 3 — WAN
Ayrıntılı plan: [FAZ3-PLAN.md](FAZ3-PLAN.md) (iş listesi 3.1–3.10).

| # | Görev | Spec |
|---|---|---|
| 27 | STUN istemcisi ve NAT tipi tespiti | §10.4 |
| 28 | Hole punching: aday toplama, PROBE, öncelikler, peer-reflexive | §10.2–10.3 |
| 29 | TURN relay ve relay modunda hopping | §10.5 |
| 30 | Acil durumun sinyal kanalı üzerinden koordinasyonu | §12 |
| — | Bellekte NAT benzetimi (sans-io test altyapısı, 3.3) | §18 |
| 31 | NAT simülasyon matrisi (Linux netns + iptables + tc netem, CI'da) | §18 |
| 32 | Gerçek WAN testi: ev Wi-Fi ↔ mobil hotspot | §18 |

### Faz 4 — Masaüstü
Plan (taslak): [FAZ4-PLAN.md](FAZ4-PLAN.md) — `hop-app` çekirdeği, uyku/ağ değişimi, Tauri kabuğu, QR eşleştirme (#26), arayüz, paketleme.

| # | Görev | Spec |
|---|---|---|
| 33 | Tauri 2 masaüstü uygulaması (v1 arayüzünün yeniden kullanımı) | §15 |

### Faz 6 — Android ([FAZ6-PLAN.md](FAZ6-PLAN.md))
| # | Görev | Spec |
|---|---|---|
| 67 ✅ | 6.1 Araçlar + `hop-service` + `hop-ffi` (UniFFI) + Android derlemesi | §16 |
| 68 ✅ | 6.2 Uygulama iskeleti (Compose, ilk açılış, kişiler) | §16 |
| 69 ✅ | 6.3 Sohbet ekranı | §16 |
| 70 ✅ | 6.4 Arka plan: ön plan servisi, ağ değişimi, Doze (#34) | §16 |
| 71 ✅ | 6.5 Dosya + sesli mesaj | §16 |
| 38 ✅ | 6.6 Push ile uyandırma (FCM): sunucu içeriksiz "uyan" bildirimi gönderir, uygulama P2P bağlanıp mesajı alır | §16 |
| 72 ✅ | 6.7 Testler, gerçek deneme, imzalı APK, belgeler | §18 |
| 35 | iOS — **opsiyonel**, bu fazda yok (APNs için Apple Developer hesabı gerekir) | §16 |

### Açık teknik işler
| # | Görev |
|---|---|
| ~~55~~ ✅ | **Sunucu güvenliği (tamam, 2026-11-28):** SSH yalnızca anahtar + fail2ban, güvenlik duvarı, coturn'de özel IP'lere relay yasağı (SSRF) ve kotalar, hop-server systemd kısıtlamaları ve hız sınırları, otomatik güncellemeler, DB yedeği, izleme |
| — | Relay → doğrudan yola geri dönüş (ağ düzelince) |
| — | coturn relay port aralığını genişletme (şu an 41 port ≈ 6 eşzamanlı oturum) |
| ✅ | Hesap silme komutu; VDS'teki test hesapları ve eski `harvester-relay` servisinin temizliği (tamam, 2026-11-28) |
| — | Masaüstü otomatik güncelleme; isteğe bağlı Apple imzası/noter onayı |

## ❓ Açık kararlar

| # | Karar | Spec |
|---|---|---|
| 36 | Açık kararlar: K1–K4 ✅ (2026-11-29); **K5** alan adı Aralık başında alınacak; **K6** lisans MIT OR Apache-2.0 (açılmaya hazır) | §17 |
