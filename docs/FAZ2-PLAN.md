# Faz 2 Planı — Sunucu: hesap, arkadaşlık, sinyal, STUN/TURN

| | |
|---|---|
| **Durum** | Plan — 2026-11-23 |
| **Önceki** | Faz 1 tamamlandı (LAN'da tüm protokol) |
| **Sonraki** | Faz 3 — WAN (hole punching, NAT tespiti, relay) |
| **İlgili** | [protocol-v2.md](protocol-v2.md) §5, §6.1 · [ROADMAP.md](ROADMAP.md) · #36 (ertelenen kararlar) |

## 1. Amaç

Kullanıcılar birbirini **nickname** ile bulsun, **arkadaşlık isteği** göndersin, kabul edince **sunucu aracılığıyla tanışıp** doğrudan (P2P) şifreli bağlantı kursun.

Sunucunun görevi:
1. **Dizin:** nickname → açık anahtar (kimlik)
2. **Arkadaşlık:** istek, kabul, ret
3. **Varlık:** arkadaşın çevrimiçi mi?
4. **Sinyal:** çevrimiçi iki arkadaş arasında şifreli el sıkışma ve adres bilgisini taşımak
5. **STUN/TURN** (coturn): dış adres öğrenme ve son çare relay

**Mesaj içeriği sunucudan geçmez.** Relay'e düşülen durumda bile uçtan uca şifrelidir; sunucu okuyamaz.

### Kapsam

| Faz 2'de | Faz 3'e kalan |
|---|---|
| Sunucu (hesap, dizin, arkadaşlık, varlık, sinyal) | STUN ile dış adres, NAT tipi tespiti |
| coturn kurulumu ve doğrulaması | Hole punching (IPv4), port tahmini |
| Sunucu üzerinden oturum kurma: **yerel (LAN) ve global IPv6 adaylarıyla** | TURN relay ve relay modunda hopping |
| Anahtar güveni (sabitleme, değişim uyarısı, güvenlik numarası) | Acil durumun sinyal kanalından koordinasyonu |
| Çevrimdışı mesaj kuyruğu (#37) | NAT simülasyon matrisi, gerçek WAN testleri |
| VDS güvenliği ve dağıtım | |

Faz 2 sonunda iki cihaz **aynı ağdayken** ya da **ikisinde de global IPv6 varken** sunucu üzerinden bulunup bağlanabilir. IPv4 NAT arkasından bağlantı Faz 3'te gelir.

LAN modu (`hop listen` / `hop connect <ad> <ip>` / `hop pair`) sunucusuz çalışmaya devam eder.

## 2. Mimari

```
 Peer A (hop)                     VDS                          Peer B (hop)
 ┌──────────┐   WSS (TLS 1.3)   ┌───────────────────────┐   WSS   ┌──────────┐
 │ hop-core │◄─────────────────►│ hop-server (Rust)     │◄───────►│ hop-core │
 │ hop-net  │  kimlik doğrulama │  axum + WebSocket     │         │ hop-net  │
 │ hop-cli  │  dizin, arkadaşlık│  SQLite (hesap, istek,│         │ hop-cli  │
 └────┬─────┘  varlık, sinyal   │   arkadaşlık, push)   │         └────┬─────┘
      │                         ├───────────────────────┤              │
      │──── STUN / TURN ───────►│ coturn (3478, 3479)   │◄─────────────│
      │                         └───────────────────────┘              │
      └══════════ doğrudan UDP/TCP, şifreli, port hopping ═════════════┘
                 (aday sırası: LAN → IPv6 → IPv4 hole punching → relay)
```

- **hop-server:** Rust, tokio + rustls (TLS 1.3, ring) + tokio-tungstenite (WebSocket), rusqlite (SQLite, WAL modu). `crates/hop-server`. Mesaj tipleri, TLS sabitleme ve istemci bağlantısı sunucu ile istemcinin paylaştığı `crates/hop-proto`'da.
- **coturn:** Hazır, olgun TURN/STUN sunucusu; kendimiz yazmıyoruz.
- **Dağıtım:** Docker Compose (hop-server + coturn), kalıcı veritabanı volume'u, otomatik yeniden başlatma.

## 3. Kimlik ve hesap

- **Hesap = cihazın Ed25519 kimlik anahtarı.** Şifre yok. Sunucuya bağlanırken cihaz bir meydan okumayı (challenge) imzalar (§6.1). Bu kod zaten var (`Identity::sign`).
- **Nickname:** `[a-z0-9_]{3,20}`, küçük harf, benzersiz. Büyük harf küçültülür; başka karakter (Unicode benzer harfler dahil) kabul edilmez, böylece `а`(Kiril)/`a` taklidi olmaz. `admin`, `root`, `hop`, `support` gibi adlar ayrılmıştır. Kayıtta verilebilir ya da sonradan `set_nickname` ile atanır; değiştirilebilir (eski nickname 30 gün başkasına verilmez, eski sahibi geri alabilir). Kural kodu: `hop_proto::nickname`.
- **E-posta / telefon:** Faz 2'de yok. İleride doğrulama koduyla eklenebilir (e-posta kolay, SMS ücretli). Veritabanı şeması buna hazır tutulur.
- **Çoklu cihaz:** Faz 2'de bir hesap = bir cihaz. Çoklu cihaz (telefon + bilgisayar aynı hesap) ileride ayrı iş.
- **Hesap silme:** Kullanıcı kendi hesabını `delete_account` ile siler (`hop account delete --yes`, masaüstünde Ayarlar → "Hesabı sil"). Sunucu tek işlemde hesabı, arkadaşlıkları ve bekleyen istekleri (iki yönde) ve push jetonunu siler. Nickname **30 gün bekletilir** (`set_nickname`'deki bırakma kuralıyla aynı): bu sürede kimse alıp silinen kişiyi taklit edemez; aynı kimlik yeniden kayıt olursa geri alabilir. Davet kaydı kalır (kod yeniden kullanılamaz). Çevrimiçi arkadaşlara yalnızca `presence {online:false}` gider; ayrı bir "arkadaş silindi" bildirimi yok, sonraki `friends` listesinde hesap görünmez ve `signal` `not_friends` döner. Arkadaşların kişi listesindeki sabitlenmiş anahtar (TOFU) durur: 30 gün sonra adı başka biri alırsa onlara "anahtar değişti" uyarısı çıkar. İstemci önce sunucudaki hesabı, sonra bu cihazdaki profili siler (kimlik ve anahtar zinciri kaydı, kişiler, giden kutusu, okundu bilgileri, arşiv, QR kodları, sesli mesajlar; sunucu ve masaüstü ayarları kalır); sunucuda silinemezse yerelde hiçbir şeye dokunulmaz. Yönetici: `hop-server account list/delete` (test hesaplarını temizlemek için).

### Kapalı sunucu (#36 / K4, geçici karar)

- Sunucuya yeni hesap ancak **davet koduyla** açılabilir. Kod sunucuda `hop-server invite create` ile üretilir: tek kullanımlık, süreli.
- **Neden:** VDS'nin bant genişliği (TURN) ve veritabanı yabancılar tarafından kullanılamaz. Ayarla "açık kayıt"a çevrilebilir.
- Sinyal ve TURN kimlik bilgisi **yalnızca arkadaş olan** iki hesap arasında verilir. Böylece spam ve kötüye kullanım engellenir.

## 4. Anahtar güveni (önemli)

Kişinin anahtarı sunucudan alındığı için **ele geçirilmiş ya da kötü niyetli bir sunucu kendi anahtarını verip araya girebilir** (MITM). Önlemler (Signal / WhatsApp yaklaşımı):

1. **İlk kullanımda sabitleme (TOFU):** Arkadaşın anahtarı kabul anında kişi listesine yazılır. Sonraki bağlantılarda sunucu farklı bir anahtar gösterirse **bağlantı kurulmaz** ve kullanıcı uyarılır: "X'in güvenlik anahtarı değişti".
2. **Güvenlik numarası:** İki kimlik anahtarından türetilen, iki tarafta aynı görünen sabit bir sayı: `SHA-256("hop/v2 safety number" ‖ sıralı sign_pub_A ‖ sign_pub_B)`'nin ilk 25 baytı, 5'er baytlık parçalar `mod 100000` → **5'li gruplar halinde 25 hane (~83 bit)**, ileride QR. İlk planda 12 hane (~40 bit) vardı; o boy, numarası tutan bir anahtar bulana kadar anahtar üreterek makul donanımla aşılabildiği için büyütüldü. Yalnızca imza anahtarlarına bağlıdır (cihaz sertifikası yenilense de değişmez). Test vektörü OpenSSL + Python ile bağımsız doğrulandı. Telefonda/yüz yüze karşılaştırılıp **"doğrulandı"** işaretlenir. Arayüzde doğrulanmış ve doğrulanmamış kişiler ayrı görünür (`hop contacts`: ✓ / ·).
5. **Uygulama (2.8):** Kişi satırı `ad hop2:… source=pair|server|manual verified=0|1 [nickname=…]` (eski satırlar okunur). `hop pair` ile eklenen kişi doğrulanmış sayılır (6 haneli kod karşılaştırıldı). Sunucu kimliği kişiye `peer_id` ile bağlanır; aynı nickname için farklı `peer_id` gelirse bağlantı reddedilir ve uyarı verilir. Yeni anahtar ancak `hop remove` + yeniden ekleme ile kabul edilir ve doğrulanmamış başlar. Aynı imza anahtarıyla yenilenen cihaz sertifikası güveni bozmaz.
3. **`hop pair` (LAN, SAS):** Yüz yüze eşleştirme doğrudan "doğrulandı" sayılır.
4. **Sunucunun kendisi:** İstemci, sunucunun TLS sertifikasını sabitler (§9). Böylece başka bir sunucu kendini bizim sunucu gibi gösteremez.

## 5. Veritabanı (SQLite)

```sql
accounts(
  peer_id     TEXT PRIMARY KEY,          -- base32, 26 karakter
  identity    BLOB NOT NULL,             -- PublicIdentity (sign_pub + DeviceCert, 136 bayt)
  nickname    TEXT UNIQUE,               -- NULL: henüz seçmedi
  created_at  INTEGER NOT NULL,
  last_seen   INTEGER
)
invites(
  code        TEXT PRIMARY KEY,          -- rastgele, tek kullanımlık
  created_at  INTEGER NOT NULL,
  expires_at  INTEGER NOT NULL,
  used_by     TEXT,                      -- peer_id; şema v3: hesap silinince de kalır
  used_at     INTEGER
)
friend_requests(
  from_peer   TEXT NOT NULL REFERENCES accounts(peer_id),
  to_peer     TEXT NOT NULL REFERENCES accounts(peer_id),
  created_at  INTEGER NOT NULL,
  PRIMARY KEY (from_peer, to_peer)
)
friendships(
  peer_a      TEXT NOT NULL,             -- peer_a < peer_b
  peer_b      TEXT NOT NULL,
  created_at  INTEGER NOT NULL,
  PRIMARY KEY (peer_a, peer_b)
)
nickname_holds(                          -- şema v2: bırakılan nickname 30 gün bekletilir
  nickname    TEXT PRIMARY KEY,
  peer_id     TEXT NOT NULL,             -- eski sahibi geri alabilir (v3: hesap silinse de)
  released_at INTEGER NOT NULL
)
push_tokens(                             -- Faz 5 (#38), şema şimdiden
  peer_id     TEXT PRIMARY KEY REFERENCES accounts(peer_id),
  platform    TEXT NOT NULL,             -- 'fcm'
  token       TEXT NOT NULL,
  updated_at  INTEGER NOT NULL
)
```

- **Mesaj, ve hatta mesaj meta verisi tutulmaz.** Varlık bilgisi (kim çevrimiçi) sadece bellekte durur.
- Yedek: Günlük `sqlite3 .backup`, 7 gün saklama.
- Şema v3 (hesap silme): `invites.used_by` ve `nickname_holds.peer_id` sütunlarının `accounts`'a yabancı anahtarı kaldırıldı (tablolar yeniden kurularak, veriler korunur); silinen hesabın davet kaydı ve nickname bekletmesi hesaptan sonra da kalır. Eski sunucu ikilisi v3 veritabanını açmaz; güncellemeden önce yedek alınır (`deploy/install.sh`).

## 6. Sunucu protokolü (WebSocket, JSON)

Her mesajın bir `t` (tip) alanı ve istek/cevap eşleştirmesi için bir `id`'si vardır. Hatalar `{"t":"error","id":…,"code":…,"msg":…}` biçimindedir.

| Yön | Mesaj | Açıklama |
|---|---|---|
| C→S | `hello {identity}` | Kimlik (sertifika doğrulanır) |
| S→C | `challenge {nonce}` | 32 bayt |
| C→S | `auth {sig}` | `Ed25519("hop/v2 rendezvous" ‖ SHA-256(sunucu sertifikası) ‖ nonce)` — imza o sunucuya bağlı, başka sunucuya aktarılamaz |
| S→C | `welcome {peer_id, registered, nickname}` | Hesap yoksa `registered=false` |
| C→S | `register {invite, nickname?}` | Davet koduyla hesap açma → `registered {peer_id, nickname}`. Nickname alınmışsa hesap açılmaz, davet kodu harcanmaz |
| C→S | `set_nickname {nickname}` | → `nickname_set {nickname}` (normalleştirilmiş) |
| C→S | `lookup {nickname}` | → `found {nickname, peer_id, identity}` ya da `not_found`. İstemci kimliği doğrular ve `peer_id`'nin ondan türediğini kontrol eder. Hesap gerektirir |
| C→S | `friend_request {to}` | `to` = peer_id → `request_sent`. Karşı çevrimiçiyse anında `friend_request_in {from}`; değilse istek bekler. Karşı taraf da istek göndermişse doğrudan arkadaş olunur. En fazla 50 bekleyen giden istek |
| C→S | `requests` | → `requests_list {incoming, outgoing}` |
| C→S | `respond {from, accept}` | Kabulde iki tarafa `friend_added {friend}` (kabul edene cevap, gönderene bildirim). Ret → `ok`; gönderene **bildirilmez** |
| C→S | `friends` | → `friends_list {friends}`: her biri `peer_id, nickname, identity, since, online` |
| S→C | `presence {peer_id, online}` | Hesap bağlanınca/çıkınca **yalnızca çevrimiçi arkadaşlarına** bildirilir (ikinci girişte tekrar bildirilmez) |
| C→S | `signal {to, blob}` | Sadece arkadaş + çevrimiçi; `blob` Noise mesajı (sunucu okuyamaz), ≤ 4 KiB → `ok`, ya da `not_friends` / `peer_offline` / `peer_busy` |
| S→C | `signal_in {from, blob}` | İçerik değiştirilmeden iletilir |
| C→S | `turn_credentials` | coturn REST: `username = bitiş:peer_id`, `password = base64(HMAC-SHA1(sır, username))`, 10 dk → `turn_credentials {username, password, ttl, urls}`. En az bir arkadaş gerekir; TURN ayarlı değilse `unavailable`. Formül OpenSSL ile üretilmiş test vektörüyle doğrulanır |
| C→S | `delete_account` | Kendi hesabını sil → `account_deleted`, ardından sunucu bağlantıyı kapatır. Hesap, arkadaşlıklar, bekleyen istekler (iki yönde) silinir; nickname 30 gün bekletilir. Çevrimiçi arkadaşlara `presence {online:false}`. Hesap yoksa da `account_deleted` (yeniden denemek güvenli). Kimlik doğrulaması gerekir (§3 "Hesap silme") |
| C→S | `push_register {platform, token}` | Faz 5 |
| C↔S | `ping` / `pong` | 25 sn'de bir (NAT ve vekil sunucu zaman aşımlarına karşı) |

WebSocket yolu `/v1`, mesaj boyu en fazla 8 KiB, ikili çerçeve kabul edilmez. `hello`+`auth` 10 sn içinde bitmeli; kimlik doğrulanmadan gelen başka bir mesaj bağlantıyı kapatır. Kimliği doğrulanmış bağlantı 90 sn sessiz kalırsa kapatılır.

**Hata kodları:** `bad_request`, `unauthorized`, `not_registered`, `already_registered`, `invalid_invite`, `invalid_nickname`, `nickname_taken`, `not_found`, `already_friends`, `too_many_pending`, `session_replaced`, `not_friends`, `peer_offline`, `peer_busy`, `unavailable`, `rate_limited`, `internal`.

**Tek bağlantı:** Faz 2'de bir hesap = bir cihaz. Aynı hesap yeniden bağlanırsa eski bağlantı `session_replaced` ile kapatılır, bildirimler yenisine gider. Çevrimiçi bilgisi yalnızca bellekte tutulur.

**Oran sınırları:** Bağlantı başına saniyede 20 mesaj (token kovası, 40'lık patlama payı; 2.2'de uygulandı), `lookup` dakikada 30 (2.3'te uygulandı), `friend_request` saatte 20 (2.4'te uygulandı); aşılırsa bağlantı kapatılır.

## 7. Akışlar

**Kayıt:**
1. `hop server set wss://188.132.198.43 --pin sha256:…`
2. `hop register <davet> <nickname>`

**Arkadaş ekleme:**
1. A: `hop find bob` → peer_id ve güvenlik numarası gösterilir.
2. A: `hop request bob` → B'ye istek gider.
3. B: `hop requests` → `hop accept alice` (B o an çevrimdışıysa istek bekler).
4. Kabulde iki taraf da birbirinin kimliğini kişi listesine yazar (TOFU sabitleme). İstenirse sonra `hop verify bob` ile güvenlik numarası karşılaştırılır.

**Bağlantı** (2.7'de uygulandı, `hop_net::rendezvous`):
1. B'nin istemcisi çevrimiçi olmalı (`hop online`: sunucuya bağlı bekler, gelen bağlantıları otomatik kabul eder).
2. A: `hop connect bob`.
3. Sunucu üzerinden Noise IK (`signal`): mesaj 0 → mesaj 1 → START.
4. Ardından adım 0 `HOP_ANNOUNCE`: adaylar (LAN IPv4, global IPv6) yine şifreli `signal` ile gider.
5. İki taraf adaylara PROBE atar; ilk doğrulanan yol kullanılır.
6. Port hopping başlar. Sunucu artık sadece yedek kontrol kanalıdır.

**Uygulama ayrıntıları (2.7):**
- Sinyal blob'u: `0x48 ‖ sürüm ‖ tür ‖ oturum_kimliği[8] ‖ gövde`; türler `HS0`, `HS1`, `CANDS`, `SELECT`, `ABORT`. `HS0`/`HS1` Noise IK mesajları, `CANDS`/`SELECT` Noise transport ile şifreli (sunucu adayları da göremez).
- Adaylar (bu sürüm): yönlendirme tablosundan yerel IPv4 ve global IPv6, her biri için ayrı PROBE soketi. STUN/TURN adayları Faz 3.
- PROBE paketleri veri anahtarlarını kullanmaz: `HKDF-Expand(S, "hop/v2 probe")` ile ayrı anahtar, rastgele nonce, göndereni taşır (yansıtılan kendi paketi reddedilir). İlk 1 sn 50 ms, sonra 200 ms arayla.
- Yolu başlatan seçer (§10.3 öncelik, ilk doğrulamadan sonra 200 ms daha iyisi beklenir) ve `SELECT` ile adım 0'a kalan süreyi bildirir. Karşı taraf, seçilen adayla aynı ailedeki doğrulanmış PROBE kaynağını kullanır.
- Kabul eden taraf: sunucunun bildirdiği gönderen el sıkışmadaki kimlikle aynı olmalı ve kimlik yerel kişi listesinde olmalı.
- Gerçek deneme (Mac ↔ Kali, sunucu Kali'de): oturum 61 ms'de kuruldu, global IPv6 yolu seçildi, port değişimleri boyunca mesaj RTT 7–10 ms.

**Çevrimdışı (#37, 2.10'da uygulandı):** B çevrimdışıysa mesaj A'da ⏳ olarak bekler. B çevrimiçi olunca (`presence`) A otomatik bağlanıp teslim eder (✓✓). İçerik sunucuya **hiç** uğramaz.

- **Uygulama mesajı** (`hop_core::app`, oturumun güvenilir kanalında): `TEXT = 0xA1 ‖ 1 ‖ id[16] ‖ sent_at_ms u64 ‖ metin`, `RECEIPT = 0xA1 ‖ 2 ‖ id[16]`. `0xA1` ile başlamayan veri eski sürümün düz metni sayılır (geçerli UTF-8 `0xA1` ile başlayamaz).
- **Durumlar:** ⏳ kuyrukta (karşı erişilemedi) → ✓ oturumda gönderildi → ✓✓ karşının uygulaması kaydedip makbuz döndü. (FCM ile "karşıya bildirim gitti" ara durumu Faz 5'te.) "Okundu" yok.
- **Giden/gelen kutusu:** `~/.hop/outbox/<PeerId>`, `~/.hop/inbox/<PeerId>`; 0600, klasörler 0700, atomik yazma. Makbuzu gelmeyen her mesaj (canlı sohbettekiler dahil) sonraki oturumda yeniden gönderilir; alıcı kimliğe bakıp çift kaydetmez. Teslim edilmiş giden mesajlar 7 gün sonra silinir.
- **Her oturumun başında** iki taraf da o kişi için bekleyenlerini gönderir; tek oturum iki yönü de boşaltır.
- **Kim bağlanır:** `hop online` bir arkadaşın çevrimiçi olduğunu görünce, ona bekleyen mesaj varsa bağlanır. Karşılıklı bekleyen mesajda kilitlenmemek için `peer_id`'si küçük olan hemen, büyük olan 3 sn sonra bağlanır; bağlanırken aynı kişiden istek gelirse büyük olan kendi denemesini bırakıp gelen isteği kabul eder.
- **Teslim kipi:** bekleyenleri gönder, makbuzları bekle (en fazla 20 sn; gelmezse ✓ kalır, sonra yeniden), karşının bekleyenleri için 1,5 sn daha açık kal, kapat.
- **Kapsam dışı:** iki taraf hiç aynı anda çevrimiçi olamazsa sunucuda şifreli bekletme (prekey/X3DH gerektirir), birden fazla `hop` sürecinin aynı kutuya eşzamanlı yazması (dosya kilidi yok; son yazan kazanır).
- **Gerçek deneme (VDS üzerinden):** Kali kapalıyken Mac'te 2 mesaj ⏳; Mac `hop online`; Kali `hop online` olunca Mac kuyruğu kendiliğinden teslim etti, ikisi ✓✓; Kali'den Mac'e `hop send` hemen ✓✓.

## 8. İstemci değişiklikleri (`hop`)

| Komut | İş |
|---|---|
| `hop server set <ip:port> --pin <sha256>` / `hop server show` | Sunucu adresi + TLS sertifikası sabitleme (`~/.hop/server`) (2.9 ✅) |
| `hop register <nickname> [--invite KOD]` | Hesap aç; hesap varsa nickname'i değiştir (2.9 ✅) |
| `hop find <nickname>` | Ara; PeerId, güvenlik numarası ve kişi listesindeki durumu göster (2.9 ✅) |
| `hop request <nickname>` / `hop requests` / `hop accept <nick>` / `hop reject <nick>` | Arkadaşlık; istek ve kabulde kimlik TOFU ile sabitlenir, anahtar değiştiyse işlem durur (2.9 ✅) |
| `hop friends` | Arkadaşlar + çevrimiçi durumu; kabul edilmiş arkadaşları kişi listesine eşitler (2.9 ✅) |
| `hop verify <ad>` | Güvenlik numarasını göster, doğrulandı işaretle (2.8 ✅) |
| `hop remove <ad>` | Kişiyi sil (anahtarı değişen kişiyi yeniden eklemek için) (2.8 ✅) |
| `hop online` | Sunucuya bağlı kal; arkadaşlardan gelen bağlantıları kabul et (oturum bitince beklemeye devam), çevrimiçi olan arkadaşlara kuyruğu teslim et; istek/varlık bildirimleri (2.9, 2.10 ✅) |
| `hop send <ad> <metin>` | Karşı çevrimiçiyse hemen teslim (✓✓), değilse ⏳ kuyruğa (2.10 ✅) |
| `hop outbox` / `hop inbox [ad]` | Giden mesajlar ve durumları / gelen mesajlar (2.10 ✅) |
| `hop connect <ad>` | Adres verilmezse sunucu üzerinden bağlan (arkadaş ve çevrimiçi olmalı) (2.9 ✅) |

`HOP_CANDIDATES=ip,ip` ortam değişkeni aday adresleri elle verir (birden fazla ağ arayüzü, test).

**Gerçek deneme (2.9):** Kali'de hop-server (davetli) + `hop online`, Mac'te `hop connect bob`: kayıt → arama → istek → kabul → iki tarafta aynı güvenlik numarası → global IPv6 üzerinden doğrudan oturum, port değişimleri boyunca iki yönde mesaj, AUTO'nun TCP seçimi, karşı RTT 8 ms, saat farkı −1 ms.

- **Kişi listesi biçimi** genişler: `ad`, kimlik, `nickname`, `verified`, `source` (pair / sunucu / elle).
- **hop-net'e eklenecekler:** `signaling.rs` (WSS istemcisi, sertifika sabitleme, yeniden bağlanma — **2.6'da yapıldı**) ve aday toplama (yerel arayüzlerin IPv4/IPv6 adresleri).
- **`hop_net::signaling::SignalClient`:** tek arka plan görevi; istekler `id` ile eşleşir, `id`'siz mesajlar `Event` olarak akar. 25 sn'de bir `ping`, cevapsız kalırsa kopmuş sayılır. Kopunca 1 sn → 60 sn artan, rastgele dağıtılmış bekleme ile yeniden bağlanır ve kimlik doğrular; her bağlantıda `Event::Connected` (uygulama listeleri yeniden almalı). `session_replaced` ya da kimlik reddinde **yeniden bağlanmaz** (iki cihaz birbirini düşürmesin). `lookup` sonucundaki kimlik istemcide doğrulanır ve `peer_id`'nin ondan türediği kontrol edilir (`verify_peer`).

## 9. Sunucu (VDS) kurulumu

1. **Güvenlik (ilk iş):**
   - SSH sadece anahtarla, root şifresi değiştirilir, şifreli giriş kapatılır.
   - Otomatik güvenlik güncellemeleri.
   - Güvenlik duvarı: `22/tcp`, `443/tcp`, `3478/tcp+udp`, `3479/udp`, relay için `49160–49200/udp`. Relay aralığı küçük tutulur; ihtiyaca göre büyütülür.

   **Yapıldı (2.1, #39 — 2026-11-23):** Ubuntu 24.04.5, çekirdek 7.0.0-43.
   - `/etc/ssh/sshd_config.d/10-hop-hardening.conf`: `PasswordAuthentication no`, `KbdInteractiveAuthentication no`, `PermitRootLogin prohibit-password`, `MaxAuthTries 3`. Öncesinde 24 saatte ~17.000 başarısız şifre denemesi vardı.
   - fail2ban: `/etc/fail2ban/jail.d/hop-sshd.local` (5 deneme / 10 dk → 1 saat ban).
   - Bekleyen güncellemeler kuruldu, yeniden başlatıldı; `unattended-upgrades` zaten açıktı.
   - UFW zaten açıktı (gelen: varsayılan red). Şimdilik sadece `22/tcp` ve sunucuda önceden çalışan başka bir servisin `7778/udp` portu açık; `443`, `3478` ve relay aralığı kurulumda (2.11 / 2.12) açılacak.
   - Sunucuda genel IPv6 adresi yok (sadece link-local). İstemciler arası IPv6 için gerekmez; sunucuya IPv6 erişimi istenirse sağlayıcıdan blok istenir.
   - Kalan: root şifresi değiştirilecek (kullanıcı), ayrı `hop` servis kullanıcısı (2.12).
2. **TLS (#36 / K5, geçici karar):**
   - Alan adı yoksa **kendinden imzalı sertifika + istemcide sabitleme** (SHA-256 parmak izi). Alan adına gerek yok ve bir CA'ya güvenmekten daha güçlü.
   - Alan adı alınırsa Let's Encrypt eklenir.
3. **coturn ayarları:**
   - `use-auth-secret` + `static-auth-secret`
   - `listening-port=3478`, `alt-listening-port=3479`
   - `min-port/max-port` = relay aralığı
   - `denied-peer-ip` = özel ağ aralıkları (sunucunun iç ağına relay yoluyla erişimi engeller)
   - `no-multicast-peers`, kullanıcı başı bant genişliği kotası, `fingerprint`

   **Yapıldı (2.11, #25 — 2026-11-24):** Ubuntu paketi coturn 4.6.1 (systemd; Docker Compose'a geçiş 2.12'de değerlendirilir).
   - Ortak sır `/etc/hop/turn.secret` (0600 root); `/etc/turnserver.conf` (0640 root:turnserver, orijinali `.orig`).
   - `listening-ip`/`relay-ip` = 188.132.198.43 (genel IP doğrudan arayüzde, NAT yok), `listening-port=3478` (UDP+TCP), relay `49160–49200/udp`.
   - `use-auth-secret`, `realm=hop`, `fingerprint`, `stale-nonce=600`; `no-tls`, `no-dtls`, `no-tcp-relay`, `no-cli`, `no-multicast-peers`.
   - `denied-peer-ip`: 0/8, 10/8, 100.64/10, 127/8, 169.254/16, 172.16/12, 192.0.0/24, 192.0.2/24, 192.168/16, 198.18/15, 198.51.100/24, 203.0.113/24, 224/4+, `::1`, 64:ff9b::/96, fc00::/7, fe80::/10.
   - Kota: kullanıcı başına 4, toplam 100 allocation, oturum başına 1 MB/s.
   - UFW: 3478/udp, 3478/tcp, 49160:49200/udp (açıklamalı).
   - **3479 yok:** coturn alternatif portu yalnızca ikinci bir IP ile kullanır (RFC 5780 CHANGE_REQUEST); tek IP olduğundan port ve kuralı kaldırıldı. NAT tipi tespiti Faz 3'te başka yöntemle (iki ayrı hedefe binding ve eşleme karşılaştırması) yapılmalı.
   - **Bulunan hata:** İlk ayardaki `denied-peer-ip=::-::ffff` coturn'de **tüm IPv4 adreslerini** eşledi (genel adrese de izin verilmiyordu ve özel ağ reddi testleri yanlış kurala takılarak "geçiyordu"). `::1` ile değiştirildi; red nedenleri coturn logundan tek tek doğrulandı.
   - **Dışarıdan doğrulama** (Mac, standart kütüphaneyle yazılmış küçük STUN/TURN istemcisi; VDS'de üretilen 10 dk'lık REST kimlik bilgisiyle, sır VDS'den çıkmadan): STUN binding (dış adres alındı), kimliksiz ve yanlış şifreli allocate 401, doğru kimlikle allocate (relay portu aralıkta, ömür 600 sn), 10/8, 192.168/16, 127/8, 169.254/16'ya izin 403, genel adrese izin verildi, relay üzerinden gerçek UDP paketi ulaştı, allocation bırakıldı.
   - Kalan: TLS'li TURN (`turns:`, 5349) alan adı gerektirir; hop-server'ın `--turn-url turn:188.132.198.43:3478?transport=udp` ve aynı sırla çalıştırılması 2.12'de.
4. ~~Docker Compose~~ → **systemd** (2.12'de değiştirildi): coturn zaten Ubuntu paketi olarak systemd ile çalışıyor; tek bir ikili için VDS'ye Docker kurmak gereksiz yük ve saldırı yüzeyi. Ayrıntılar: [deploy/README.md](../deploy/README.md).

   **Yapıldı (2.12, #48 — 2026-11-24):**
   - Linux x86_64 ikilileri GitHub Actions'ta (`release.yml`, SHA-256 özetli); VDS'ye Rust kurulmadı.
   - `hop-server.service`: `hop` kullanıcısı, 443/tcp, kapalı kayıt, `--turn-url turn:188.132.198.43:3478?transport=udp`; yalnızca `CAP_NET_BIND_SERVICE`, salt okunur sistem, sistem çağrısı filtresi, bellek/görev sınırları (`systemd-analyze security`: 1.6). SIGTERM ile düzgün kapanır.
   - Yedek: `hop-server backup` (`VACUUM INTO`, 0600, son 7), günlük `hop-backup.timer`; ilk gece yedeği ve elle çalıştırma doğrulandı. `install.sh` güncellemeden önce de yedek alır.
   - Güncelleme yolu iki kez denendi: parmak izi değişmedi, öncesinde yedek alındı.
   - Sunucu parmak izi: `sha256:9dc9d5aab87ec68cb89415f7f242579db42a88b750cf28b2fd9d0276d5e4918d`
   - **Mac'ten VDS'ye gerçek deneme:** davetli kayıt, davetsiz kayıt reddi, nickname değiştirme ve bekletme, arama, istek/kabul, iki tarafta aynı güvenlik numarası, `hop turn` ile alınan kimlik bilgisinin **coturn tarafından kabulü** (relay adresi, özel ağ izinlerinin reddi, relay üzerinden gerçek UDP paketi), `hop online` ↔ `hop connect` sohbeti (IPv6, port değişimleri), sunucu yeniden başlatılınca istemcinin kendiliğinden geri bağlanması.
   - **Bulunan ve düzeltilen hatalar:** kayıtlı hesabın davetsiz `register`'ı "davet gerekli" alıyordu (artık nickname değişir); kopmada ham rustls hatası görünüyordu; hop-server SIGTERM'ü yakalamıyordu.
   - **Mac ↔ Kali, VDS üzerinden (2026-11-24):** Linux'ta 193 test geçti. Davetli kayıt, istek/kabul, iki tarafta aynı güvenlik numarası; `hop online` (Kali) ↔ `hop connect` (Mac): **IPv6 yolu** (karşı RTT 6 ms, AUTO → TCP, saat farkı +33 → +1 ms) ve `HOP_CANDIDATES` ile **LAN yolu** (karşı RTT 14 ms, AUTO → UDP); iki yönde mesaj, port değişimleri, varlık bildirimleri.
   - Kalan küçük iş: hesap silme komutu yok (deneme hesapları `e2e_alice`, `e2e_bob`, `t_alice`, `t_bob`, `mac_alice`, `kali_bob` sunucuda duruyor).
5. **Doğrulama:**
   - `turnutils_uclient` ile TURN testi, STUN ile dış adres testi.
   - `hop`'tan uçtan uca: kayıt → arkadaşlık → bağlantı.

## 10. Sunucu neyi görür, neyi görmez

| Görür | Görmez |
|---|---|
| Nickname, açık anahtarlar, arkadaşlık grafiği | Mesaj içeriği (uçtan uca şifreli) |
| Kim ne zaman çevrimiçi, IP adresleri | Oturum anahtarları, port hopping çizelgesi (sinyal içeriği şifreli) |
| Sinyal mesajlarının boyutu ve zamanı | Relay'deki paketlerin içeriği |
| Relay kullanılırsa trafik hacmi | |

## 11. Testler

- **Birim:** Nickname kuralları, davet kodu, arkadaşlık durumları, yetki kuralları (arkadaş olmayana sinyal yok, çevrimdışına sinyal yok), oran sınırları, TURN kimlik bilgisi formülü (coturn ile uyumlu test vektörü).
- **Entegrasyon (süreç içi):** Sunucu + iki istemci localhost'ta: kayıt → arama → istek → kabul → sunucu üzerinden IK el sıkışması → oturum → mesaj; anahtar değişimi uyarısı; çevrimdışı kuyruk teslimi.
- **Gerçek:**
  - VDS'ye dağıtım; Mac + Linux aynı LAN'dan sunucu üzerinden.
  - Linux ↔ Mac **IPv6** ile (bu ağda global IPv6 var).
  - coturn'ün dışarıdan STUN/TURN testi.
- **Fuzz:** Sunucu mesaj ayrıştırıcısı için yeni hedef.

## 12. İş listesi (panoya işlenecek)

| # | İş | Bağımlılık | Kaba süre |
|---|---|---|---|
| 2.1 ✅ | VDS güvenliği (SSH, güvenlik duvarı, güncellemeler) | — | 0,5 gün |
| 2.2 ✅ | hop-server iskeleti: WSS, kimlik doğrulama, SQLite, davet kodu | — | 2 gün |
| 2.3 ✅ | Dizin: nickname kayıt/arama | 2.2 | 1 gün |
| 2.4 ✅ | Arkadaşlık istekleri, kabul/ret, arkadaş listesi | 2.3 | 1,5 gün |
| 2.5 ✅ | Varlık + sinyal aktarımı (sadece arkadaşlar), TURN kimlik bilgisi | 2.4 | 1,5 gün |
| 2.6 ✅ | hop-net: sinyal istemcisi (WSS, sertifika sabitleme, yeniden bağlanma) | 2.2 | 1,5 gün |
| 2.7 ✅ | Sunucu üzerinden oturum kurma: IK, START, aday değişimi (LAN + IPv6), PROBE | 2.5, 2.6 | 2 gün |
| 2.8 ✅ | Anahtar güveni: sabitleme, değişim uyarısı, güvenlik numarası, `hop verify` | 2.4 | 1 gün |
| 2.9 ✅ | CLI komutları (`server`, `register`, `find`, `request(s)`, `accept`, `friends`, `online`, `connect <nick>`) | 2.6–2.8 | 1,5 gün |
| 2.10 ✅ | Çevrimdışı kuyruk ve teslim durumları (#37) | 2.9 | 1,5 gün |
| 2.11 ✅ | coturn kurulumu ve doğrulaması (#25) | 2.1 | 0,5 gün |
| 2.12 ✅ | Dağıtım (systemd), yedekleme, gerçek uçtan uca test | hepsi | 1 gün |
| — | QR ile eşleştirme (#26) | Arayüze (Faz 4) taşınır | — |

Mevcut #24 (rendezvous) bu planda 2.2–2.5'e, #25 (coturn) 2.11'e bölünür.

**Kaba toplam:** ~15 iş günü. Bunlar takvim değil, sıralama ve büyüklük için tahmin.

## 13. Geçici kararlar (#36 — sonra sorulacak)

| Karar | Geçici seçim |
|---|---|
| K4 Sunucu erişimi | Davet koduyla kapalı sunucu; sinyal/TURN sadece arkadaşlar arasında |
| K5 Alan adı / TLS | Kendinden imzalı sertifika + istemcide sabitleme (alan adı gerekmez) |
| Nickname | `[a-z0-9_]{3,20}`, e-posta/telefon sonra |
| Çoklu cihaz | Faz 2'de yok |
