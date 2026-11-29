# Protokol v2 — P2P Dinamik Port Hopping

| | |
|---|---|
| **Durum** | Taslak 1.4 — Faz 1 çekirdeği: §4, §6–§13 LAN'da uygulandı (UDP + TCP + AUTO, acil durum, config değişikliği, sürekli saat düzeltmesi, SAS ile eşleştirme, anahtar yenileme, OS anahtar zinciri) |
| **Tarih** | 2026-11-23 |
| **Kapsam** | Rust yeniden yazımı (masaüstü → Android → iOS), LAN + WAN |
| **Önceki sürüm** | v1 — Python (`P2P-Dynamic-Port-Switching-py/`) |

Bu doküman v2'nin **ne yaptığını ve neden öyle yaptığını** tanımlar. Kod bu dokümana göre yazılır; doküman ile kod ayrışırsa önce doküman güncellenir. "Açık karar" olarak işaretlenen maddeler henüz kesinleşmedi (bkz. §17).

---

## 1. Neden v2?

v1 LAN'da, iyi niyetli bir ağda çalışıyor. v1 incelemesinde çıkan ve v2'nin çözmesi gereken sorunlar:

| # | v1 sorunu | v2 çözümü | Bölüm |
|---|---|---|---|
| 1 | Bootstrap sonrası tüm trafik (mesaj, ACK, heartbeat, CONFIG) düz JSON | Her paket AEAD ile şifreli ve doğrulanmış | §8 |
| 2 | Paket doğrulaması yok; sahte `CONFIG_UPDATE` ile mod/port aralığı değiştirilebilir | Doğrulanamayan paket sessizce atılır; replay penceresi | §8.3 |
| 3 | Public key'ler ağdan düz metin takas ediliyor → MITM | Kimlik anahtarları QR / SAS ile doğrulanarak eşleştirilir | §4 |
| 4 | Forward secrecy yok (RSA ile parametre şifreleme) | Noise el sıkışması + adım başı anahtar zinciri | §6 |
| 5 | AUTO modunda her peer kendi ölçümüyle karar veriyor → TCP/UDP ayrışması | Adım lideri karar verir ve duyurur; hata durumunda iki taraf da UDP'ye düşer | §11 |
| 6 | Acil durum portu tek taraflı tetikleniyor → farklı portlarda kalma | Acil durum sinyal kanalıyla veya önceden açık acil portla koordineli | §12 |
| 7 | Adım geçişinde yoldaki mesajlar kayboluyor; TCP mesajları ACK ile izlenmiyor | Oturum boyunca süren güvenilir mesaj kanalı + make-before-break geçiş | §9, §10 |
| 8 | Config değişikliği ACK'sız uygulanıyor → ayrışma | İki aşamalı öneri/kabul + duyuruda config kimliği | §13 |
| 9 | Sadece LAN; NAT arkasında hesaplanan porta bağlanılamaz | STUN + hole punching + TURN yedeği, rendezvous sunucusu | §5, §10 |
| 10 | Web UI `0.0.0.0`'da, path traversal ile private key okunabiliyor | Yerel API sadece localhost + token; dosya sunma yok | §15 |
| 11 | Kayıp oranı kümülatif, hiç sıfırlanmıyor | Pencereli ölçüm, EWMA | §11.2 |
| 12 | 50 ms polling, bloklayan handshake | Olay güdümlü async (tokio) | — (uygulama) |

## 2. Hedefler ve kapsam dışı

**Hedefler**
- İki peer arasında, LAN'da ve WAN'da (NAT arkasında, mobil veride) çalışan, uçtan uca şifreli mesajlaşma.
- Kullanılan portun zaman adımlarına göre, dışarıdan tahmin edilemeyecek şekilde değişmesi (Moving Target Defense).
- Ağ koşuluna göre taşıma seçimi (UDP / TCP), iki tarafta **her zaman aynı** kararla.
- Mobil uyumluluk: ağ değişimi (Wi-Fi ↔ mobil veri), pil, arka plan kısıtları.
- Sunucunun (rendezvous/TURN) mesaj içeriğini **okuyamaması**.

**Kapsam dışı (v2.0)**
- İkiden fazla peer'lı grup / mesh.
- Çevrimdışı mesaj saklama (store-and-forward).
- Trafik analizine karşı tam koruma (zamanlama, boyut, IP adresleri) — §14'te sınırları açıkça yazılı.
- Ele geçirilmiş cihaz (root'lu telefon, zararlı yazılım).

## 3. Tehdit modeli

| Saldırgan | Yapabildikleri | v2'nin hedefi |
|---|---|---|
| **Yol dışı (off-path) tarayıcı** | İnternetten port tarar, rastgele paket gönderir | Aktif portu bulamamalı; bulsa bile cevap alamamalı, paket enjekte edememeli |
| **Pasif dinleyici (on-path)** | Trafiği görür (Wireshark, ISP, aynı Wi-Fi) | İçerik, paket tipi, mesaj sınırları okunamamalı |
| **Aktif ortadaki adam (MITM)** | Paket değiştirir, siler, tekrar oynatır, araya girer | El sıkışmayı ele geçirememeli; değiştirilmiş/tekrarlanmış paket kabul edilmemeli |
| **Meraklı sunucu** | Rendezvous ve TURN'ü işletir, tüm sinyal ve relay trafiğini görür | İçerik ve oturum anahtarları görülememeli; sadece metadata görür (kim, ne zaman, ne kadar) |
| **Aynı LAN'daki kötü niyetli cihaz** | Yerel servislere bağlanır | Yerel API'ye erişememeli |

**Dürüst sınır:** Pasif dinleyici aktif portu zaten görür. Port hopping'in değeri **yol dışı** saldırgana karşıdır: hizmetin hangi portta olduğunu bilmeyen biri hedef alamaz, ve doğrulanmamış paketlere hiç cevap verilmediği için port taramada "kapalı/filtreli" görünür.

## 4. Kimlik ve eşleştirme

### 4.1 Cihaz kimliği
Her cihaz ilk açılışta iki anahtar üretir:

| Anahtar | Tür | Görevi |
|---|---|---|
| `id_sign` | Ed25519 | Uzun ömürlü kimlik. Rendezvous'ta kimlik doğrulama, cihaz sertifikası imzalama |
| `noise_static` | X25519 | Noise el sıkışmasındaki statik anahtar |

- **Cihaz sertifikası:** `DeviceCert = { noise_static_pub, created_at, sig = Ed25519(id_sign, "hop/v2 device-cert" ‖ noise_static_pub ‖ created_at) }`. İki anahtarın aynı cihaza ait olduğunu bağlar; `noise_static` gerekirse kimlik değişmeden yenilenebilir.
- **PeerId:** `base32(SHA-256(id_sign_pub))[0..26]`. Kullanıcıya gruplanmış biçimde gösterilir: `K7QF-M2XA-…`.
- **Peer indeksi:** İki peer'dan PeerId **metni** (base32 karakter dizisi, ASCII sırası) küçük olan **indeks 0 (A)**, diğeri **indeks 1 (B)**. v1'deki elle girilen `--peer-id` kalkar.
- Private key'ler platformun güvenli deposunda tutulur (§16).

### 4.2 Eşleştirme (bir kez yapılır)
Amaç: v1'deki "public key ağdan geliyor, kime ait olduğu bilinmiyor" sorununu kapatmak.

1. **QR ile (tercih edilen):** A ekranında QR gösterir: `hop2://pair?id=<PeerId>&k=<id_sign_pub>&r=<rendezvous-host>&t=<tek kullanımlık token>`. B okutur. Ardından B, A'ya bağlanır (Noise XX) ve el sıkışmada A'nın gösterdiği anahtar doğrulanır. Token, A'nın bilinmeyen eşleştirme isteklerini reddetmesini sağlar.
2. **SAS ile (uzaktan):** QR mümkün değilse Noise XX el sıkışması yapılır; iki ekranda `SAS = u32_be(HKDF-Expand(HKDF-Extract(salt = yok, h), "hop/v2 sas", 4)) mod 10^6` (6 hane) gösterilir, kullanıcılar telefonda/sesli karşılaştırır ve onaylar.
   - **LAN uygulaması (`hop pair`):** Bekleyen taraf keşif portunda (55000) dinler, diğeri bağlanır. Noise XX'in 3 mesajından sonra iki ekranda SAS görünür.
   - Her kullanıcı kararını (kodlar aynı mı + kişi adı) verir. Karar 1 bayt olarak, el sıkışmanın transport şifrelemesiyle karşı tarafa gönderilir ve karşının kararı beklenir (en fazla 180 sn).
   - Kişi **yalnızca iki taraf da onaylarsa** kaydedilir; bir taraf reddederse iki tarafta da hiçbir şey kaydedilmez.
   - Araya giren bir saldırgan iki tarafla ayrı XX el sıkışması yapmak zorunda kalır. Handshake hash'leri farklı olacağından kodlar 10⁻⁶ dışında tutmaz.
   - Aynı porta IK (oturum) ile gelen bağlantı XX bekleyen tarafta (ya da tersi) Noise hatasıyla reddedilir.
3. Onaylanan karşı taraf **kişi listesine** `{PeerId, id_sign_pub, DeviceCert, doğrulandı: evet/hayır}` olarak kaydedilir. Doğrulanmamış kişi arayüzde açıkça uyarıyla gösterilir.

## 5. Mimari

```
 Cihaz A                          Sunucu                          Cihaz B
┌──────────┐   WSS (TLS 1.3)   ┌─────────────────┐   WSS      ┌──────────┐
│ hop-core │◄─────────────────►│ rendezvous      │◄──────────►│ hop-core │
│ hop-net  │  sinyal (E2E      │  (Rust, axum)   │            │ hop-net  │
└────┬─────┘  şifreli bloblar) ├─────────────────┤            └────┬─────┘
     │                         │ coturn          │                 │
     │──── STUN (3478/3479) ──►│  STUN + TURN    │◄── STUN ────────│
     │                         └───────▲─────────┘                 │
     │                                 │ (yedek: relay)            │
     └════════ doğrudan UDP/TCP, şifreli, port hopping ════════════┘
```

| Bileşen | Görevi | Neyi görür |
|---|---|---|
| **Rendezvous** | Peer kaydı (PeerId → bağlantı), şifreli sinyal bloblarını iletme, TURN kimlik bilgisi üretme | PeerId'ler, IP'ler, zamanlama, blob boyutları. **İçerik değil.** |
| **coturn (STUN)** | Cihazın NAT arkasındaki dış adresini/portunu söyler; NAT tipi testi | Dış IP:port |
| **coturn (TURN)** | Doğrudan bağlantı kurulamazsa trafiği aktarır | Şifreli paketler, IP:port |
| **Peer** | Her şey: el sıkışma, hopping, şifreleme, karar mantığı | — |

LAN'da sunucu olmadan da çalışılabilir (v1 davranışı): sinyal kanalı yerine doğrudan bootstrap kullanılır (bkz. §6.4).

## 6. Oturum kurulumu

### 6.1 Rendezvous oturumu (cihaz ↔ sunucu)
WebSocket üzerinden TLS 1.3, mesajlar JSON (v2.0; ileride CBOR).

```
C → S  {"t":"hello", "peer_id", "sign_pub", "cert"}
S → C  {"t":"challenge", "nonce"}                     (32 bayt rastgele)
C → S  {"t":"auth", "sig": Ed25519("hop/v2 rendezvous" ‖ server_host ‖ nonce)}
S → C  {"t":"ok"}
C → S  {"t":"send", "to": <PeerId>, "blob": <base64>}
S → C  {"t":"recv", "from": <PeerId>, "blob": <base64>}   | {"t":"offline","to":…}
C → S  {"t":"turn_cred"}
S → C  {"t":"turn_cred", "username", "password", "ttl", "uris":[…]}
```
- TURN kimlik bilgileri coturn'ün `use-auth-secret` (REST API) yöntemiyle üretilir: `username = <bitiş-unix>:<PeerId>`, `password = base64(HMAC-SHA1(paylaşılan_sır, username))`, ömür 10 dk.
- Sunucu oran sınırlaması uygular (bağlantı/sn, blob/sn, blob boyutu ≤ 4 KiB).
- Sunucu `blob` içeriğini **yorumlamaz**; bloblar §6.2'deki Noise mesajlarıdır.

### 6.2 Peer el sıkışması (Noise)
- Kayıtlı kişiler: **`Noise_IK_25519_ChaChaPoly_BLAKE2s`** (başlatan, karşı tarafın statik anahtarını bilir → 1 RTT).
- İlk eşleştirme: **`Noise_XX_25519_ChaChaPoly_BLAKE2s`**.
- **Prologue:** sabit `"hop/v2"`. PeerId'ler prologue'a konamaz, çünkü IK'de karşı taraf, başlatanın kim olduğunu ilk mesajı çözene kadar bilmez. Kimlik bağlama zaten Noise'un kendisiyle sağlanır: her iki statik anahtar `h`'ye karışır ve hello'daki sertifika bu statik anahtarla eşleşmek zorundadır.
- Mesajlar sinyal kanalı üzerinden taşınır (WAN) ya da doğrudan bootstrap soketi üzerinden (LAN, §6.4). Hangi desenin (IK/XX) kullanıldığı taşıma katmanında belirtilir.

**Hello payload'ı** (her taraf bir kez gönderir, her zaman şifreli bir Noise mesajında):

| Alan | Boyut | Not |
|---|---|---|
| sürüm | 1 | `1` |
| `sign_pub` + `DeviceCert` | 136 | §4.1 |
| oturum parametreleri | 17 | §6.5; `interval_ms u32, port_min u16, port_max u16, mode u8, heartbeat_ms u32, start_delay_ms u32` |
| yetenekler | 1 | bit0 IPv6, bit1 doğrudan TCP; bilinmeyen bitler yok sayılır |
| `random` | 32 | başlatanınki `r_i`, karşı tarafınki `r_r` |
| `t_send` | 8 | göndericinin yerel saati (ms) |
| `t_prev_recv` | 1 + 8 | göndericinin bizim önceki mesajımızı aldığı an (yoksa bayrak 0) |

Toplam 204 bayt; fazla veya eksik bayt hata sayılır.

| Desen | Mesaj 0 (başlatan →) | Mesaj 1 (← karşı) | Mesaj 2 (başlatan →) |
|---|---|---|---|
| IK | başlatanın hello'su | karşının hello'su | — |
| XX | **boş** (henüz şifreleme anahtarı yok) | karşının hello'su | başlatanın hello'su |

**Hello alındığında yapılan kontroller** (herhangi biri başarısızsa el sıkışma iptal):
1. `DeviceCert` imzası `sign_pub` ile doğrulanır.
2. Noise'un gördüğü karşı statik anahtar = `DeviceCert.noise_static_pub`.
3. `sign_pub` kendi anahtarımız değil (kendine bağlanma).
4. Beklenen bir kişi varsa (IK'de hedef, XX'te QR'dan gelen anahtar) `sign_pub` onunla aynı. IK'de karşı taraf için başlatan ilk mesajla belli olur; uygulama sonucu kişi listesiyle karşılaştırır.

```mermaid
sequenceDiagram
    participant A as Peer A (başlatan)
    participant S as Rendezvous
    participant B as Peer B
    A->>S: send(B, mesaj 0)  [Noise IK, A'nın hello'su]
    S->>B: recv(A, mesaj 0)
    B->>S: send(A, mesaj 1)  [Noise IK, B'nin hello'su]
    S->>A: recv(B, mesaj 1)
    Note over A,B: Oturum anahtarı S türetildi, saat farkı tahmin edildi
    A->>A: adım 0 portunu aç, STUN ile dış adresi öğren
    B->>B: adım 0 portunu aç, STUN ile dış adresi öğren
    A->>S: send(B, HOP_ANNOUNCE adım 0)  [Noise transport, şifreli]
    B->>S: send(A, HOP_ANNOUNCE adım 0)
    A-->>B: PROBE (doğrudan, hole punching)
    B-->>A: PROBE / PROBE_ACK
    Note over A,B: T0 anında adım 0 başlar, artık sunucu sadece yedek kontrol kanalı
```

### 6.3 Anahtar çizelgesi
Tüm türetmeler HKDF-SHA256 ile yapılır. `h` = Noise handshake hash, `(k1, k2)` = Noise `Split()` çıktısı (snow'da `risky-raw-split` özelliğiyle `dangerously_get_raw_split()`). `r_i`/`r_r`: başlatanın ve karşı tarafın hello'sundaki rastgele değerler. `k1`/`k2` aynı zamanda sinyal kanalının anahtarlarıdır; HKDF'e etiketlenmiş girdi olarak verildikleri için türetilen anahtarlar onlardan bağımsızdır.

```
S              = HKDF-Extract(salt = h, IKM = k1 ‖ k2 ‖ r_i ‖ r_r)
sig_keys       = Noise transport CipherState'leri        → sinyal kanalı mesajları
chain_0        = HKDF-Expand(S, "hop/v2 chain", 32)
chain_{n+1}    = HKDF-Expand(chain_n, "hop/v2 next", 32)

Adım n için (chain_n'den):
  k_AB[n]      = HKDF-Expand(chain_n, "hop/v2 data A->B", 32)
  k_BA[n]      = HKDF-Expand(chain_n, "hop/v2 data B->A", 32)
  pk[n]        = HKDF-Expand(chain_n, "hop/v2 ports", 32)     → port, rol, protokol PRF anahtarı
```
- `chain_n` ve türevleri, adım `n` bittikten ve tolerans süresi `G` geçtikten sonra **bellekten silinir**. Böylece o an ele geçirilen bir cihaz durumu, geçmiş adımların trafiğini çözemez (oturum içi forward secrecy).
- **Anahtar yenileme (DH ratchet, uygulandı):** Bir anahtar zinciri en fazla **2^20 adım** kullanılabilir. Ayrıca varsayılan olarak **30 dakikada bir**, oturum kapanmadan, mevcut şifreli ve doğrulanmış kontrol kanalı içinde taze bir X25519 değişimiyle yenilenir. Yeni bir Noise el sıkışmasına gerek yoktur.
  ```
  R      = HKDF-Expand(S, "hop/v2 rekey root", 32)            (her zincirle birlikte tutulur)
  S'     = HKDF-Extract(salt = R, IKM = DH(e_A, e_B) ‖ epk_A ‖ epk_B)
  zincir' = S'den yeni zincir, adım indeksi = adım − etkin_adım
  R'     = HKDF-Expand(S', "hop/v2 rekey root", 32)
  ```
  - `R`, yeni sırrı eski oturuma bağlar: kimlik doğrulaması korunur, araya girilemez. Taze DH ise **ele geçirme sonrası güvenlik** sağlar: bir anda anahtarları çalınan cihazın sonraki trafiği yeniden korunur.
  - **Akış:**
    1. A `REKEY_INIT { id, etkin = n+4, epk_A }` gönderir.
    2. B, etkin adım henüz hazırlanmamışsa yeni zinciri hesaplar ve `REKEY_ACK { id, epk_B }` döner.
    3. İki taraf etkin adımı hazırlarken, portları ve anahtarları hesaplamadan önce yeni zincire geçer.
  - **İptal:** A, `etkin − 1` adımını hazırlarken hâlâ ACK almadıysa `REKEY_CANCEL { id }` gönderir ve 60 sn sonra yeniden dener. B iptali kendi geçişinden en az bir adım süresi önce alır; bu yüzden tek yönlü kopukluk ayrışma yaratmaz. İki yön birden bir adım süresinden uzun kopuksa ayrışma mümkündür; o zaman oturum zaten kullanılamaz durumdadır ve boşta kalma süresiyle kapanır.
  - Karşının geçici anahtarı düşük dereceli bir nokta ise (katkısız DH) yenileme yapılmaz.
  - Testte: `--rekey-interval <sn>`.

### 6.4 LAN modu (sunucusuz)
Rendezvous yoksa dinleyen taraf bir **TCP keşif portunda** (varsayılan 55000) bekler. Bu bağlantı üzerinden yalnızca şunlar geçer (her biri `u16 uzunluk ‖ veri`):

1. Noise IK mesaj 0 (başlatan → dinleyen)
2. Noise IK mesaj 1 (dinleyen → başlatan)
3. **START** (başlatan → dinleyen, sinyal kanalının Noise transport şifrelemesiyle): `start_in_ms u32`, yani adım 0'a kalan süre.

- Düz metin public key takası yoktur; anahtarlar eşleştirmeden bilinir. Dinleyen taraf yalnızca kişi listesindeki kimlikleri kabul eder.
- **Adım 0'ın zamanlaması:** Başlatan için `epoch = el sıkışma sonu + start_delay`. Başlatan `start_in = start_delay − RTT/2` gönderir (RTT, el sıkışmadaki saat örneğinden). Dinleyen için `epoch = START'ın alındığı an + start_in`. Böylece iki taraf adım 0'a aynı anda girer.
- Ardından keşif bağlantısı kapanır. Adım 0'da henüz ölçüm olmadığı için ağ durumu STABLE kabul edilir.
- **LAN'da HOP_ANNOUNCE gerekmez:** NAT olmadığı için karşı tarafın her adımdaki portu `port(n, karşı, 0)` ile hesaplanır. Karşı taraf bind yedeğine (`j ≥ 1`) düştüyse gerçek adresi, ondan gelen ilk doğrulanmış paketin kaynağından öğrenilir (peer-reflexive).

### 6.5 Oturum parametreleri
Her taraf kendi tercihini hello'da gönderir. Sonuç iki tercihin **simetrik** bir fonksiyonudur; bu yüzden iki taraf mesaj sırasından bağımsız olarak aynı sonuca ulaşır:
- **Süreler** (`interval`, `heartbeat`, `start_delay`): büyük olan seçilir (kısıtlı cihaz belirler).
- **Port aralığı:** iki aralığın kesişimi; kesişim boşsa el sıkışma iki tarafta da başarısız olur.
- **Mod:** aynıysa o; biri AUTO ise diğerinin sabit modu; iki farklı sabit mod (TCP/UDP) hata.
- **Sınırlar:** `interval` 2 sn–1 sa, `heartbeat` 200 ms–60 sn, `start_delay` 0.5–60 sn, `port_min ≥ 1024`.

| Parametre | Varsayılan | Not |
|---|---|---|
| `interval` (T) | 10 sn (masaüstü), 20 sn (mobil) | Oturum içinde değişmez (v2.0) |
| `port_min`–`port_max` | 20000–32767 | İşletim sistemlerinin geçici port aralıklarının altında (Linux/Android 32768+, macOS/Windows 49152+) |
| `mode` | AUTO | AUTO / UDP / TCP |
| `lead` (L) | max(2 sn, 0.3·T) | Bir sonraki adımı hazırlama süresi |
| `grace` (G) | 2 sn | Eski adımın açık tutulma süresi |
| `heartbeat` | 1 sn (masaüstü), 5 sn (mobil) | |
| `start_delay` | 3 sn | El sıkışma bittikten adım 0'a kadar bekleme |

## 7. Zaman ve adımlar

- Adımlar **oturum epoch'una** göre sayılır: `step = floor((t_session − T0) / T)`. Duvar saati (NTP) şartı yok; v1 gibi monotonik saat kullanılır.
- **Saat farkı tahmini:** Hello'daki `t_send`/`t_prev_recv` alanları NTP'nin dört zaman damgasını verir: `offset = ((t2 − t1) + (t3 − t4)) / 2`, `rtt = (t4 − t1) − (t3 − t2)`. IK'de ölçümü yalnız başlatan elde eder, XX'te iki taraf da. Ölçümü olmayan taraf ilk `PING/PONG` ile tamamlar. Sinyal kanalı sunucudan geçtiği için ilk tahmin kaba olabilir (onlarca ms).
- **Sürekli düzeltme** (uygulandı):
  - `PING/PONG` zaman damgaları ham yerel saat değil, **oturum saatidir** (`şimdi − epoch`, ms; epoch'tan önce negatif, i64 değer u64 alanda taşınır). Bu yüzden ölçülen `θ = ((s2 − s1) + (s3 − s4)) / 2` doğrudan iki tarafın adım saatleri arasındaki kaymadır; ideali 0'dır.
  - RTT'si 1 sn'den uzun örnekler kullanılmaz (asimetri hatası büyük).
  - Tahmin EWMA ile (α = 1/4) yumuşatılır.
  - **Salınımı önlemek için düzeltmeyi yalnızca B tarafı yapar;** A referanstır. B, `|θ| > 2 ms` ise epoch'unu tek seferde en fazla **50 ms** kaydırır (zıplama yerine yumuşak düzeltme) ve tahminden yapılan düzeltmeyi düşer.
  - Her taraf, trafikten bağımsız olarak her heartbeat'te bir PING gönderir. Böylece sadece PONG gönderen taraf da sürekli örnek alır; aksi halde düzelten taraf hiç örnek alamayabilirdi.
  - Simülasyonda 400 ms başlangıç farkı ve 500 ppm kayma (saatte ~1,8 sn) altında adım sınırları birkaç saniyede ±25 ms içine iner ve öyle kalır. Gerçek Mac ↔ Linux oturumunda ölçülen fark 0–6 ms'dir.
- **Tolerans şartı:** saat hatası < `G/2`. Aşılırsa uyarı loglanır ve bir sonraki el sıkışmada parametreler yeniden ayarlanır.

## 8. Paket formatı (veri düzlemi)

### 8.1 Dış başlık
```
+----------------+----------------------------+----------------------+---------+
| flags (1 bayt) | packet_number (8 bayt, BE) | şifreli frame'ler    | tag 16B |
+----------------+----------------------------+----------------------+---------+
flags bitleri: [7:6] sürüm (01 = v2) · [5:1] ayrılmış (0) · [0] K = anahtar fazı (adım no'nun en düşük biti)
```
- Toplam başlık 9 bayt. En küçük paket 26 bayt (en az 1 baytlık frame), en büyüğü 1200 bayt; ayrılmış bitler 0 değilse veya sürüm farklıysa paket atılır.
- **AEAD:** ChaCha20-Poly1305, anahtar `k_AB[n]` veya `k_BA[n]` (yöne göre). Nonce = `0x00000000 ‖ packet_number (BE)`. AAD = 9 baytlık başlık.
- `packet_number` her adımda 0'dan başlar. Her adımın anahtarı farklı olduğu için nonce tekrarı olmaz; sayaç adımlar arasında devam etmediği için de hop'ları birbirine bağlamak zorlaşır.
- `K` biti, geçiş anında (§10) aynı soketten iki adımın paketi gelirse hangi anahtarın deneneceğini söyler.
- UDP yükü ≤ **1200 bayt** (IPv6 asgari MTU'su 1280; parçalanma önlenir).
- TCP modunda aynı paket `uint16 uzunluk ‖ paket` olarak çerçevelenir. Uzunluk 26–1200 dışındaysa akış senkronunu kaybetmiş sayılır ve bağlantı kapatılır.
- *İleride (v2.1):* QUIC tarzı başlık koruması ile `packet_number` da gizlenebilir.

### 8.2 Frame'ler (şifreli içerik)
Bir pakette birden fazla frame olabilir. `tip (u8)` + alanlar:

| Tip | Ad | Alanlar | Güvenilir mi? |
|---|---|---|---|
| 0x00 | PADDING | paketin kalanı sıfır (tip baytı dahil); her zaman son frame | — |
| 0x01 | PING | `id u32`, `t_send u64` | hayır |
| 0x02 | PONG | `id u32`, `t_echo u64`, `t_recv u64`, `t_send u64` | hayır |
| 0x03 | MSG | `channel u8`, `seq u64`, `frag_idx u16`, `frag_cnt u16`, `len u16`, `data` | **evet** (ARQ) |
| 0x04 | ACK | `cumulative u64` (bundan küçük tüm seq'ler alındı), `largest u64` (alınan en büyük seq), `delay_ms u16`, `bitmap u64` (bit i ⇒ `largest − 1 − i` alındı); `cumulative ≤ largest + 1` | hayır |
| 0x05 | DATAGRAM | `len u16`, `data` | hayır |
| 0x06 | PROBE | `challenge [8]` | hayır |
| 0x07 | PROBE_ACK | `challenge [8]` | hayır |
| 0x3F | CLOSE | `reason u8`; güvenilir kanalda değildir, bu yüzden kapatan taraf onu hazır olan **her yoldan** (mevcut, önceki, sonraki adım) ayrı paketle gönderir. Hiçbiri ulaşmazsa karşı taraf boşta kalma süresiyle kapanır | hayır |

**Kanallar** (`MSG.channel`):
- `0` = **kontrol**: aşağıdaki mesajlar. Her MSG bir kontrol mesajı taşır (gerekirse parçalanır).
- `1` = **sohbet**: UTF-8 metin. Büyük mesajlar parçalanır (`frag_*`).

**Kontrol mesajları (kanal 0).** Sabit düzenli, big-endian. `aday` = `tür u8 (0 host, 1 srflx, 2 prflx, 3 relay, 4 mapped) ‖ aile u8 (4/6) ‖ IP (4/16 bayt) ‖ port u16 (≠ 0)`; bir mesajda en fazla 8 aday.

| Tip | Mesaj | Alanlar |
|---|---|---|
| 0x01 | HOP_ANNOUNCE | `step u64`, `n u8`, `aday × n`, `proto u8` (0 UDP, 1 TCP), `config_id u32` |
| 0x02 | PATH_STATS | `step u64`, `rtt_ms u16` (0xFFFF = ölçüm yok), `loss_permille u16` (≤ 1000), `samples u16` |
| 0x03 | CANDIDATES | `step u64`, `n u8`, `aday × n` — o adımın yerel adayları (ör. STUN ile öğrenilen dış adres). Karşı taraf o adımın karşı adresini bundan alır (henüz doğrulanmış paket gelmediyse) ve doğrulanana kadar 100 ms arayla PROBE atar. AUTO müzakeresini etkilememesi için `HOP_ANNOUNCE`'tan ayrıdır (Faz 3.4) |
| 0x10 | CONFIG_PROPOSE | `config_id u32`, `effective_step u64`, `bayraklar u8` (bit0 mod, bit1 port aralığı, bit2 port değiştirme aralığı; en az biri), [`mode u8`], [`port_min u16`, `port_max u16`], [`interval_ms u32`, 2000–3600000] |
| 0x11 | CONFIG_ACCEPT | `config_id u32`, `kabul u8` (0/1), `sebep u8` |
| 0x20 | EMERGENCY | `step u64`, `seviye u8` (1–3), `n u8`, `aday × n` |
| 0x30 | REKEY_INIT | `id u32`, `effective_step u64`, `epk [32]` (X25519 geçici açık anahtar) |
| 0x31 | REKEY_ACK | `id u32`, `epk [32]` |
| 0x32 | REKEY_CANCEL | `id u32` |

- Bilinen bir tipin bozuk gelmesi **protokol hatasıdır** ve oturumu kapatır. **Bilinmeyen tip yok sayılır** (ileriye uyumluluk).
- Her adım geçişinde taraflar biten adımın `PATH_STATS`'ını gönderir: RTT ARQ'nun SRTT'si, kayıp `yeniden gönderilen / ilk kez gönderilen` (binde).

**Kodlama kuralları:** Bir pakette en az bir frame bulunur. `MSG` için `frag_cnt ≥ 1` ve `frag_idx < frag_cnt` olmalıdır. Bilinmeyen frame tipi, kesik alan veya sıfır olmayan padding paketin tamamını geçersiz kılar. Boyut gizleme için (§14) paket, toplam uzunluğu 256'nın katı olacak şekilde padding'le büyütülebilir; 1200 bayt sınırı aşılmaz.

### 8.3 Alma kuralları
1. Başlık geçersiz, sürüm bilinmiyor veya AEAD doğrulaması başarısızsa paket **sessizce atılır**: hiçbir cevap, ICMP hatası ya da log spam'i olmaz. Dışarıdan port "filtreli" görünür.
2. **Replay penceresi:** her (yön, adım) için 128 bitlik kayan pencere. Daha önce görülen veya pencerenin gerisinde kalan `packet_number` atılır. Pencere **yalnızca AEAD doğrulaması başarılı olduktan sonra** güncellenir; sahte paketler pencereyi kaydıramaz.
   Sıra: uzunluk/başlık → anahtar fazı → replay ön kontrolü → AEAD → pencereyi güncelle → frame'leri çöz.
3. `PROBE_ACK` sadece **doğrulanmış** `PROBE`'a, aynı boyutta gönderilir; bu yüzden amplifikasyon olmaz.

## 9. Güvenilir mesaj kanalı
- **Sıra numarası:** Her parça (MSG frame'i) bir `seq` alır. `seq` tüm kanallar için tek bir sayaçtır, **oturum boyunca** artar ve adım değişiminde sıfırlanmaz.
- **Yol değişimi:** Gönderilmiş ama ACK'lanmamış parçalar yeni yoldan hemen yeniden gönderilir. Bu kayıp sayılmaz ve geri çekilmeyi artırmaz. Böylece v1'deki "geçiş anında mesaj kaybı" ortadan kalkar.
- **Parçalama:** Mesaj en fazla 256 KiB olabilir. `FRAGMENT_SIZE = 1132` baytlık parçalara bölünür (bir parça + bir ACK tek pakete sığar), parçalar ardışık `seq`'ler alır. Boş mesaj tek bir boş parçadır.
- **ACK:** Alıcı MSG içeren her pakete (tekrar olsa bile) ACK ile cevap verir. ACK iki onay taşır:
  - `cumulative`: bundan küçük tüm seq'ler alındı. Bitmap'in kapsamadığı eski kayıplar da bununla kapanır.
  - `largest` + 64 bitlik `bitmap`: sıra dışı gelenler için seçici onay.
  - Henüz hiçbir seq alınmadıysa ACK gönderilmez; `largest` her zaman gerçekten alınmış bir seq'i gösterir.
- **RTO** (RFC 6298): `SRTT`, `RTTVAR` EWMA; `RTO = SRTT + max(1 ms, 4·RTTVAR)`, alt sınır 200 ms, üst sınır 5 sn, ilk değer 1 sn.
  - Her zaman aşımında o parçanın beklemesi iki katına çıkar (en fazla 5 sn). Yeni bir onay gelince sıfırlanır.
  - Karn kuralı: birden fazla gönderilmiş bir parçanın ACK'inden RTT örneği alınmaz. Örnekten alıcının bildirdiği `delay_ms` düşülür.
- **Akış kontrolü:**
  - Gönderici en fazla 256 onaylanmamış parçayı yolda tutar; kuyruk 4 MiB ile sınırlıdır (aşılırsa mesaj reddedilir).
  - Alıcı `cumulative`'den en fazla 1024 seq ileriyi tamponlar; daha ilerisi atılır, gönderen tekrar gönderir.
- **Teslim:** Alıcı seq ile tekrarları eler, parçaları birleştirir ve mesajları **sıralı** teslim eder.
  - Tutarsız parça (ortadan başlayan mesaj, kanal veya `frag_cnt` değişimi) protokol hatasıdır.
- **Ölçüm:** Gönderici adım başına `gönderilen / yeniden gönderilen / onaylanan` sayaçlarını tutar; AUTO kararı (§11.2) bunları kullanır.
- **TCP modu:** Aynı katman kullanılır. Böylece TCP ↔ UDP geçişinde teslim garantisi kesintisiz devam eder.

## 10. Port hopping — make-before-break

### 10.1 Port, rol ve protokol fonksiyonları
```
PRF(n, etiket, ...) = HMAC-SHA256(pk[n], etiket ‖ ...)

port(n, i, j)  = port_min + (u64(PRF(n, "port", i, j)[0..8]) mod (port_max − port_min + 1))
                 i = peer indeksi (0/1), j = deneme no (0 normal, 1..3 bind hatası yedeği)
                 aynı host'ta (localhost testi) port(n,0,j) == port(n,1,j) ise B için +1 (sarmalı)
emerg(n, i, k) = aynı formül, etiket "emerg", k = acil durum seviyesi (1..3)
leader(n)      = PRF(n, "role")[0] & 1            → bu adımın lideri (0 → A, 1 → B)
proto_roll(n)  = u64(PRF(n, "proto")[0..8]) mod 100
```
- `pk[n]` sadece iki peer'ın bildiği oturum anahtarından türediği için **portlar yol dışı saldırgan tarafından tahmin edilemez**.
- 64 bitlik değer üzerinden mod alındığı için modulo yanlılığı ihmal edilebilir (< 2⁻⁴⁸).
- **Bind hatası:** `port(n,i,0)` kullanımdaysa sırayla `j = 1..3` denenir. Gerçekte kullanılan port zaten duyuruda (§10.2) bildirildiği için bu hata ölümcül değildir.

### 10.2 Adım n → n+1 zaman çizelgesi

```
           adım n                                   adım n+1
|──────────────────────────────|────────────────────────────────────────|
                   ▲ PREPARE    ▲ SWITCH          ▲ CLOSE(n)
            start(n+1) − L    start(n+1)      start(n+1) + G
```

1. **PREPARE** (`start(n+1) − L`):
   - `port(n+1, ben, j)` üzerinde yeni soket açılır.
   - NAT arkasındaysa ve port korunmuyorsa (§10.4) bu soketten STUN isteği atılır → dış adres öğrenilir.
   - Mevcut yoldan kontrol kanalına **`HOP_ANNOUNCE`** gönderilir:
     `{ step: n+1, adaylar: [host v4/v6, srflx, relay?], proto, config_id }`
2. **PUNCH:** Karşının duyurusu gelince yeni soketten tüm adaylarına `PROBE` gönderilir: ilk 1 sn'de 50 ms aralıkla, sonra 200 ms. Doğrulanmış `PROBE`'a `PROBE_ACK` ile cevap verilir. Beklenmeyen bir kaynaktan gelen doğrulanmış `PROBE`'un adresi **peer-reflexive aday** olarak öğrenilir; tek tarafı simetrik NAT olan durumlar bu sayede çözülür.
3. **SWITCH** (`start(n+1)`): Yeni yol iki yönde doğrulandıysa gönderim yeni yola alınır.
   - Doğrulanmadıysa (ya da yeni yol koptuysa) **geç hop**: gönderim, eski yol açık kaldığı sürece (`start(n+1) + G`'ye kadar) eski yoldan devam eder, yeni yol kurulmaya çalışılır.
   - O da başarısız olursa → acil durum (§12).
4. **CLOSE** (`start(n+1) + G`): Eski soket kapatılır, `chain_n` ve türevleri silinir.

```mermaid
sequenceDiagram
    participant A
    participant B
    Note over A,B: adım n — yol P(n) aktif
    A->>A: PREPARE: soket(n+1) + STUN
    B->>B: PREPARE: soket(n+1) + STUN
    A->>B: HOP_ANNOUNCE(n+1) [P(n) üzerinden]
    B->>A: HOP_ANNOUNCE(n+1) [P(n) üzerinden]
    A-->>B: PROBE [soket(n+1)]
    B-->>A: PROBE + PROBE_ACK [soket(n+1)]
    A-->>B: PROBE_ACK
    Note over A,B: start(n+1): gönderim P(n+1)'e geçer
    Note over A,B: start(n+1)+G: P(n) kapanır, anahtar(n) silinir
```

### 10.3 Aday öncelikleri
1. Global IPv6 host adresi (NAT yok; router'daki durum tutan güvenlik duvarı karşılıklı PROBE ile açılır)
2. IPv4 LAN host adresi
3. Server-reflexive (STUN) adresi / peer-reflexive adres
4. Relay (TURN) adresi

Tüm adaylar paralel denenir. İlk doğrulanan yol kullanılır; ancak 200 ms içinde daha yüksek öncelikli bir yol doğrulanırsa o tercih edilir.

### 10.4 NAT tipi tespiti
Oturum başında ve ağ değiştiğinde, aynı soketten coturn'ün iki portuna (3478 ve `alt-listening-port` 3479) STUN isteği atılır:

| Sonuç | Anlamı | Strateji |
|---|---|---|
| Dış port = yerel port, iki istekte aynı | Port koruyan, uç noktadan bağımsız eşleme | Adım başı STUN atlanabilir; dış port = hesaplanan port (v1'e en yakın davranış) |
| Dış port iki istekte aynı, yerel porttan farklı | Uç noktadan bağımsız eşleme (cone) | Her adımda STUN + hole punching |
| Dış port iki istekte farklı | Uç noktaya bağımlı eşleme (simetrik) | Karşı taraf cone ise peer-reflexive ile çalışır; iki taraf da simetrikse relay |

**Gizlilik ödünleşimi:** Adım başı STUN, sunucunun her adımın dış portunu görmesi demektir. Port koruyan NAT'ta STUN atlanarak bu sızıntı azaltılır.

### 10.5 Relay modunda hopping
Doğrudan yol yoksa her iki peer coturn'den TURN allocation alır. Her adımda:
- yeni yerel soket + yeni allocation (yeni relay portu),
- karşının relay adresi için `CreatePermission` + `ChannelBind`.

Saldırganın gördüğü yüzey sunucudaki relay portudur; o da adım başı değişir. TURN kimlik bilgisi süresi dolmadan yenilenir.

**Relay'e geçiş (kurulumda):** Relay kullanabilen taraf `CANDS` listesine yetenek işareti olarak bir `relay` türü aday koyar (adres anlamsız, `0.0.0.0:3478`; PROBE edilmez). Başlatan `probe_timeout` içinde doğrudan yol doğrulayamazsa ve iki tarafta da işaret varsa `SELECT`'te TURN sunucusunun adresini `relay` türünde gönderir. İki taraf da sunucudan kendi kimlik bilgisini alır; oturumun `peer_ip`'si TURN sunucusunun IP'sidir. Relay modunda ana yolun karşı adresi yalnızca karşının `CANDIDATES` ile bildirdiği relay adresidir (adım 0'da sinyal bağından), o gelene kadar gönderilmez; LAN acil yolları kullanılmaz. Allocation'lar: önceki + mevcut + sonraki adım (taraf başına en çok 3); adım kapanınca `Refresh(lifetime=0)` ile bırakılır.

### 10.6 UPnP / NAT-PMP / PCP
İsteğe bağlı bir ek aday kaynağıdır: destekleniyorsa eşlenen port, öncelik 3'te aday olarak eklenir. Asla tek yol olarak kullanılmaz; CGNAT ve mobil veride çalışmaz.

## 11. Taşıma seçimi (AUTO) — senkron karar

### 11.1 Karar kuralı
- `mode = UDP` veya `TCP` ise sabit. Ancak TCP sadece **doğrudan yolda** mümkündür (LAN, global IPv6, açık port) ve iki tarafın da el sıkışmada `tcp_direct` yeteneğini bildirmesi gerekir. WAN/NAT/relay yolunda TCP istenirse UDP kullanılır ve kullanıcı uyarılır.
- **TCP'de roller:** Adım `n`'in lideri (`leader(n)`, §10.1) kendi hesaplanan portunda (`port(n, lider, j)`, bind hatasında `j = 1..3`) dinler ve yalnızca karşı tarafın IP'sinden gelen ilk bağlantıyı kabul eder. Diğer taraf kendi hesaplanan portuna bind edip (`SO_REUSEADDR`) liderin aday portlarına sırayla, 200 ms arayla bağlanmayı dener. Lider PRF'ten geldiği için dinleyen taraf adımdan adıma değişir. Yol, bağlantı kurulunca "hazır" sayılır; paketler `u16 uzunluk ‖ paket` ile çerçevelenir (§8.1).
- **TCP yolunun kapanışı:** Önce kuyruktaki paketler yazılır, sonra yazma yönü kapatılır (FIN) ve karşı taraf kapatana kadar (en fazla 1 sn) okunmaya devam edilir. Okunmamış veri varken soketi bırakmak RST'ye yol açar ve karşının henüz okumadığı son paketleri yok edebilir. Bir TCP bağlantısı beklenmedik şekilde koparsa o yol hazır sayılmaz ve gönderim diğer hazır yola geçer.
- `mode = AUTO` için, adım `n+1`'in **lideri** (`leader(n+1)`) karar verir:
  ```
  durum     = CONGESTED, eğer max(RTT_A, RTT_B) > 200 ms veya max(kayıp_A, kayıp_B) > %5
              STABLE, diğer durumda
  eşik      = 50 (STABLE) | 20 (CONGESTED)          ← v1/SDD 5.2 değerleri korunur
  proto     = proto_roll(n+1) ≥ eşik ? UDP : TCP
  TCP mümkün değilse proto = UDP
  ```
- **Akış** (adım `n+1` için, `start(n+1) − L` anında, kontrol kanalı üzerinden):
  1. Lider kararı hesaplar ve `HOP_ANNOUNCE { step: n+1, proto }` gönderir.
     - Karar **UDP** ise lider hemen UDP yolunu kurar; uyuşmazlık riski yoktur, çünkü takipçi ya UDP'yi alır ya da süre aşımında zaten UDP'ye düşer.
     - Karar **TCP** ise lider takipçinin yansıtmasını bekler.
  2. Takipçi duyuruyu alınca kararı uygular (kendisi TCP desteklemiyorsa UDP) ve aynı değeri `HOP_ANNOUNCE` ile geri yansıtır.
  3. Lider yansıtmayı alınca, değer aynıysa onu, farklıysa UDP'yi kullanır.
  4. Yol (soket / TCP bağlantısı) ancak karar kesinleşince kurulur.
- **Süre aşımı:** Takipçi `start(n+1) − L/2`'ye kadar duyuru alamazsa UDP'yi seçer; geç gelen duyuruyu yok sayar ve yansıtmaz. Lider `start(n+1) − L/4`'e kadar yansıtma göremezse UDP'yi seçer. Liderin süresi daha geç olduğu için takipçinin süresi içinde gönderdiği bir yansıtmanın ulaşması için en az `L/4` (≥ 500 ms) vardır. **İki taraf hata durumunda da aynı sonuca (UDP) yakınsar.**
  - Kalan tek uyuşmazlık durumu, yansıtmanın `L/4`'ten fazla gecikmesidir. O adımda yeni yol çalışmaz; gönderim önceki yoldan sürer (geç hop) ve sonraki adım bağımsız olarak yeniden müzakere edilir. Bu kadar gecikme zaten ciddi bir bağlantı sorunudur (§12).
- **Müzakere edilmeyen adımlar:** Adım 0 ve uyku sonrası atlanan adımlar (zaman kalmadığında) AUTO'da UDP'dir.
- LAN sürümünde `HOP_ANNOUNCE` sadece AUTO kararı için kullanılır ve aday listesi boştur; WAN'da (§10.2) adayları da taşıyacaktır.

### 11.2 Ölçüm
- Her peer adım başına `PATH_STATS { step, rtt_ms, loss_permille, samples }` gönderir.
- RTT: güvenilir kanalın SRTT'si (RFC 6298, EWMA α = 1/8).
- Kayıp (adım başına): `(ARQ yeniden gönderimleri + cevapsız PING'ler) / (ilk gönderimler + PING'ler)`. PING'ler sayıldığı için sohbet boştayken de kayıp görülür.
- Durum, son 3 adımın penceresiyle hesaplanır. Kayıp örnek sayısıyla ağırlıklandırılır. v1'deki gibi kümülatif değildir; eski kayıplar pencereden çıkınca unutulur.
- Değerlendirme **iki tarafın kötü olanına** göre yapılır (yerel SRTT ve ölçüm ↔ karşının son `PATH_STATS`'ı). Kararı yalnızca lider verdiği için iki tarafın girdilerinin birebir aynı olması gerekmez.

## 12. Acil durum (koordineli)

**Tetikleyici:** `D = 3 × heartbeat` süre boyunca karşıdan hiç doğrulanmış paket gelmemesi. Geç hop (§10.2) eski yoldan trafiği sürdürdüğü için normal bir hop sessizlik yaratmaz.

**Seviyeler:**

| Seviye | Eylem |
|---|---|
| 1 | `emerg(n, i, 1)` portlarına mini-hop (§10.2 adımları, duyuru sinyal kanalından) |
| 2 | `emerg(n, i, 2)` + STUN ile adaylar yeniden toplanır |
| 3 | Relay (TURN) |

**Koordinasyon** (v1'deki "tek taraflı geçiş" sorununun çözümü):
1. **WAN** (uygulandı, Faz 3.8; sunucu üzerinden kurulan oturumlarda, LAN acil yollarına ek olarak):
   - Sessizliği (`D`) fark eden taraf `EMERGENCY { step, 1, adaylar }` mesajını sinyal bağından (§6.2 `LINK`, bağ anahtarıyla şifreli; sunucu içeriği okuyamaz) gönderir ve ana yolunun dış adresini STUN ile yeniden öğrenir. Yeni aday da sinyalden `CANDIDATES` olarak gider (ağ değişimi, düşen NAT eşlemesi).
   - Karşı taraf beklemeden kendi adaylarıyla `EMERGENCY { step, 1 }` cevabı verir ve dış adresini yeniden öğrenir. Gelen adaylar ana yolun karşı adresinin yerine geçer; iki taraf doğrulanana kadar PROBE atar.
   - Sessizlik sürdükçe her yeni adımda (adım başına bir kez) tekrarlanır.
   - Sessizlik başladıktan `2 × D` sonra hâlâ paket yoksa seviye 3: `EMERGENCY { step, 3 }`, iki taraf da sunucudan TURN kimlik bilgisi alır; açık ana soketler allocation alır, relay adresleri sinyalden gider (oturumun geri kalanı relay modunda, §10.5). TCP modunda (`mode = TCP`) seviye 3 yoktur.
   - Yol sağlıklıyken sinyalden hiçbir şey gitmez.
2. **LAN / sunucu yok** (uygulandı):
   - Her adımın seviye 1 acil portu (`emerg(n, i, 1)`) adım hazırlanırken ana yolla birlikte açılır ve **pasif** tutulur: doğrulanmamış paketler atılır, hiç cevap verilmez.
   - Sessizliği fark eden taraf seviye 1'e geçer: tüm trafiği (onaylanmamış ARQ verisi dahil, hemen) kendi acil soketinden karşının acil portuna gönderir ve 200 ms arayla `PROBE` yollar.
   - Karşı taraf, **mevcut adımın** acil soketine doğrulanmış bir paket aldığı an aynı seviyeye geçer ve cevabı oradan verir. Tek yönlü engelde bile (sadece bir taraf sessizlik görür) geçiş böylece koordineli olur.
     - Sadece CLOSE taşıyan paketler (CLOSE her yoldan gider, §8.2) ile önceki/sonraki adımın acil yolundan gelen paketler geçiş sayılmaz.
   - Seviye 1'de de `D` süre sessizlik sürerse seviye 2'ye çıkılır: `emerg(n, i, 2)` açılır ve oraya gönderilir. Seviye 2 portu pasif açık tutulmadığı için bu adım iki tarafın da sessizlik görmesine dayanır (iki yönlü engel). Tek yönlü engelde seviye 1 zaten yeterlidir.
   - **Acil yollar her zaman UDP'dir** (adımın ana yolu TCP olsa bile). Seviye 3 (relay) WAN'a aittir.
3. Acil durum yalnızca o adım için geçerlidir. Bir sonraki adım normal ana yolla başlar; o da engelliyse süreç tekrar eder.

**Test benzetimi:** `HOP_DEBUG_BLOCK_STEPS=3,4` ortam değişkeni, sürücünün bu adımların **ana** yoluna gelen paketleri düşürmesini sağlar (güvenlik duvarı engeli benzetimi, root gerektirmez). Bir tarafta verilirse tek yönlü, iki tarafta verilirse iki yönlü engel olur.

## 13. Çalışırken konfigürasyon değişikliği
- `mode`, `port_min/max` ve `interval` (port değiştirme aralığı, Faz 4.7) değiştirilebilir. CLI'da `/mode auto|udp|tcp`, `/set port-range MIN-MAX` ve `/set interval SANİYE`; masaüstünde Ayarlar → aralık (açık sohbetlere önerilir).
- **Aralık değişikliği:** etkin adım `e`'nin başlangıcı eski takvimle hesaplanır ve sabit kalır; `e` ve sonrası yeni aralıkla ilerler (`start(k) = start(e) + (k − e)·T_yeni`). İki taraf da takvimi anlaşılan `e`'ye bağlar (uyku sonrası adım atlansa bile aynı). Takvim epoch'a göre tutulduğu için saat düzeltmesi bozmaz. **Son değiştiren kazanır:** sırayla yapılan değişikliklerde en son kabul edilen geçerlidir; iki taraf aynı anda önerirse ikisi de "meşgul" ile reddedilir ve uygulama rastgele 0,5–2,5 sn bekleyip yeniden dener (biri önce geçer, diğeri sonra uygulanır). Uygulama yeni değeri sonraki oturumlar için de varsayılan yapar (el sıkışmadaki "büyük olan" kuralı iki taraf aynı değerdeyken etkisizdir). Eski sürümler bit2'yi bozuk mesaj sayıp oturumu kapatır: iki taraf da güncel olmalı.
- Aynı anda en fazla **bir** bekleyen değişiklik olabilir (iki tarafta toplam).
- **Akış:**
  1. Öneren `CONFIG_PROPOSE { config_id, effective_step = n+3, değişiklikler }` gönderir (`n` mevcut adım).
  2. Karşı taraf doğrular ve `CONFIG_ACCEPT { config_id, kabul, sebep }` ile cevap verir. Kabul ettiyse `effective_step`'ten itibaren uygular.
  3. Değişiklikler, etkin adım **hazırlanırken** (`start(e) − L`), portlar ve taşıma kararı hesaplanmadan önce uygulanır. Böylece iki taraf aynı adımdan itibaren yeni aralıkta ve modda çalışır. Acil portları da yeni aralıktan hesaplanır.
- **Red sebepleri** (`sebep`): 1 etkin adım uygun değil (karşı tarafta zaten hazırlanmış ya da 100 adımdan uzak), 2 desteklenmiyor (ör. doğrudan TCP yok), 3 meşgul (bekleyen başka değişiklik var). Yerel olarak 4 = kabul zamanında gelmedi.
- **Öneren** değişikliği **sadece** `CONFIG_ACCEPT`'i etkin adımı hazırlamadan önce aldıysa uygular; aksi halde öneriyi bırakır.
- **Geç kabulde yakalama (ayrışmanın kapanması):** Kabul, öneren etkin adımı hazırladıktan sonra gelirse iki taraf geçici olarak ayrışır (kabul eden yeni, öneren eski ayarla). Öneren geç gelen kabulü görünce değişikliği **bir sonraki hazırladığı adımda** uygular. Arada kalan en fazla 1–2 adımda ana ve acil portlar uyuşmayabilir; trafik ARQ ile bekletilir, yakalama sonrası iletilir. Bu durum ancak kontrol kanalı yaklaşık bir adım süresi kadar kesikse oluşur.
- `config_id`'ler iki taraf arasında çakışmasın diye öneren peer indeksini içerir: `id = sayaç × 2 + indeks`.
- *İleride:* `HOP_ANNOUNCE.config_id` (şu an 0) ile her adımda iki tarafın etkin config'inin karşılaştırılması ve ayrışmanın daha erken tespiti.

## 14. Güvenlik özellikleri ve sınırlar

| Özellik | Durum |
|---|---|
| İçerik gizliliği (pasif dinleyiciye karşı) | ✅ ChaCha20-Poly1305 |
| Bütünlük ve kaynak doğrulama | ✅ AEAD; doğrulanamayan paket atılır |
| Replay koruması | ✅ Adım başı anahtar + 128 bitlik pencere |
| MITM direnci | ✅ Eşleştirmede doğrulanmış kimlik + Noise IK/XX |
| Forward secrecy | ✅ Noise ephemeral DH + adım anahtar zinciri silme |
| Ele geçirme sonrası güvenlik | ✅ 30 dakikada bir DH ratchet ile anahtar yenileme |
| Port tahmin edilemezliği (yol dışı saldırgana karşı) | ✅ Oturum anahtarından türeyen PRF |
| Port tahmin edilemezliği (yol üstü saldırgana karşı) | ❌ Aktif port trafikte görünür |
| Hop'lar arası bağlanamazlık | ❌ IP adresleri aynı kalır; zamanlama ilişkilendirilebilir |
| Metadata gizliliği (sunucuya karşı) | ⚠️ Sunucu kimin kiminle, ne zaman, ne kadar konuştuğunu görür |
| Mesaj boyutu gizliliği | ⚠️ İsteğe bağlı padding (256 baytlık kovalara yuvarlama) |
| DoS dayanıklılığı | ⚠️ Rendezvous tek nokta; LAN modu ve doğrudan yol sunucusuz devam eder |

## 15. Yerel arayüz / API
- Masaüstünde Tauri IPC kullanılır, HTTP sunucusu yoktur. CLI'da hata ayıklama için HTTP gerekiyorsa sadece `127.0.0.1`'e bağlanır, rastgele bir token ister ve CORS kapalıdır.
- Arayüz dosyaları binary'ye gömülür; dosya sistemi yolundan dosya sunulmaz (v1'deki path traversal açığının kalıcı çözümü).
- Mobilde arayüz uygulamanın içindedir; dışarıya açık hiçbir port yoktur.

## 16. Platform notları

| Konu | Masaüstü | Android | iOS |
|---|---|---|---|
| Anahtar deposu | **Uygulandı:** OS anahtar zinciri (macOS Keychain, Linux Secret Service, Windows Credential Manager); yoksa 0600 dosya. `hop key-store keyring\|file` ile taşıma | Android Keystore (anahtar sarma) | Keychain / Secure Enclave (sarma) |
| Arka plan | Sorun yok | Foreground service gerekir; Doze'da heartbeat seyrekleşir | Arka planda soketler askıya alınır → oturum yeniden kurulur; ileride push ile uyandırma |
| Ağ değişimi | Nadir | Wi-Fi ↔ hücresel sık | Aynı |
| Ağ değişince | Adaylar yeniden toplanır, NAT testi tekrarlanır, hemen acil durum seviye 1 hop'u tetiklenir | | |
| Pil | — | `interval ≥ 20 sn`, heartbeat 5 sn | Aynı |
| İzinler | — | `INTERNET`, foreground service | Local Network izni (LAN modu) |

## 17. Açık kararlar

| # | Soru | Karar / durum |
|---|---|---|
| K1 | TCP v2'de kalsın mı? (WAN'da P2P TCP pratikte çalışmıyor) | ✅ **Karar (2026-11-24):** kalır, yalnızca doğrudan yollarda (LAN, global IPv6); NAT ve relay yollarında UDP. Projenin TCP/UDP geçişi kimliği korunur |
| K2 | QUIC kullanılsın mı? | ✅ **Karar (2026-11-24):** hayır. İki tarafın da adresi kasıtlı değiştiği için QUIC'in bağlantı taşıma özelliği bu modele oturmuyor; kendi ince ARQ katmanımız yeterli |
| K3 | Adım başı STUN (sunucu portları görür) mi, gizlilik için daha seyrek mi? | ✅ **Karar (2026-11-24):** NAT türüne göre — port koruyanda atla, cone'da her adımda, simetrikte relay/prflx. Ağ değişince NAT yeniden ölçülür (Faz 6.4) |
| K4 | Rendezvous kişi listesi tutsun mu (spam'e karşı izin listesi)? | ✅ **Karar (2026-11-29):** öneriden sıkı uygulandı — hesap yalnızca davet koduyla (kapalı sunucu), sinyal ve uyandırma yalnızca **arkadaşlar** arasında, arkadaşlık/arama/uyandırma/kimlik doğrulama hız sınırlı (Faz 2, 6.6). Yabancı biri bağlantı isteği bile gönderemez |
| K5 | Sunucu alan adı ve TLS sertifikası | ⏳ **Ertelendi:** alan adı **Aralık 2026 başında** alınacak. O zamana kadar IP (`188.132.198.43:443`) + kendi imzalı sertifika ve uygulamaya gömülü parmak izi (pinning, K10). Alan adına geçişte parmak izi doğrulaması sürer; sunucu taşınırsa yalnızca DNS değişir |
| K6 | Lisans / depo açıklığı | ✅ **Karar (2026-11-29):** lisans **MIT OR Apache-2.0** (Rust ekosisteminin alışkanlığı; herkes her amaçla kullanabilir). Açmadan önce geçmiş tarandı: sır yok; gerçek IP adresleri belgeleme aralıklarıyla değiştirildi, commit e-postası GitHub gizli adresine çevrildi. Depoyu herkese açmak kullanıcının kararı |

## 18. Doğrulama ve test planı
- **Test vektörleri:** Sabit `S` için `port/leader/proto_roll/anahtar` çıktıları dosyada tutulur; her platform aynı sonucu üretmeli.
- **Birim testleri:** paket ayrıştırma, replay penceresi, ARQ, saat tahmini, config ayrışma çözümü.
- **Deterministik ağ simülasyonu:** `turmoil` crate'i ile gecikme, kayıp, bölünme ve saat kayması senaryoları.
- **NAT matrisi:** Linux network namespace + `iptables` ile {port koruyan, cone, simetrik} × {port koruyan, cone, simetrik}; `tc netem` ile gecikme/kayıp. Beklenen sonuç: simetrik–simetrik dışındaki her kombinasyonda doğrudan yol.
- **Fuzzing:** `cargo-fuzz` ile paket ve frame ayrıştırıcı, sinyal mesajları.
- **Gerçek WAN:** Mac (ev Wi-Fi) ↔ Linux ↔ telefon (hücresel hotspot).
- **Metrikler:** hop başarı oranı, hop süresi, geç hop oranı, mesaj teslim oranı, relay'e düşme oranı, uçtan uca gecikme. v1 ile karşılaştırmalı benchmark.

## 19. Uygulama yol haritası (özet)

| Faz | İçerik | Bu dokümandaki bölümler |
|---|---|---|
| 1 | `hop-core` (paket, anahtar çizelgesi, PRF, ARQ, durum makinesi) + `hop-cli`, LAN modu — **v0 tamam:** UDP, make-before-break hopping, sohbet. Eksik: TCP/AUTO (§11), acil durum (§12), config değişikliği (§13), PING/PONG ile sürekli saat düzeltmesi (§7) | §4, §6.3–6.5, §7–§11, §13 |
| 2 | `hop-server` (rendezvous) + coturn (docker-compose) | §6.1 |
| 3 | WAN: STUN, NAT testi, hole punching, relay, acil durum koordinasyonu | §10.2–10.6, §12 |
| 4 | Masaüstü uygulaması (Tauri 2) | §15 |
| 5–6 | Android, iOS | §16 |

---

### Kaynaklar
- Noise Protocol Framework — noiseprotocol.org/noise.html
- RFC 8489 (STUN), RFC 8656 (TURN), RFC 8445 (ICE), RFC 5780 (NAT davranış tespiti)
- RFC 5869 (HKDF), RFC 8439 (ChaCha20-Poly1305), RFC 6298 (RTO hesabı)
- RFC 9000/9001 (QUIC; başlık koruması fikri)
- coturn — `use-auth-secret` / TURN REST API
