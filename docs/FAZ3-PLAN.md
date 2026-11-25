# Faz 3 Planı — WAN: STUN, hole punching, TURN relay

> Durum: **taslak** (2026-11-24). Faz 2 tamamlandı; bu belge Faz 3'ün kapsamını, tasarımını ve
> iş sırasını tanımlar. Spec: [protocol-v2.md](protocol-v2.md) §10–§12, §18.

## 1. Amaç

İki cihaz **hangi ağda olursa olsun** (ev Wi-Fi, okul ağı, mobil veri, CGNAT) bağlanabilsin ve port
hopping sürsün. Öncelik sırası değişmez: önce doğrudan yol, olmazsa sunucu üzerinden şifreli relay.

| Bugün (Faz 2 sonu) | Faz 3 sonunda |
|---|---|
| Aynı LAN ✅ | ✅ |
| İki tarafta global IPv6 ✅ | ✅ |
| Biri ya da ikisi IPv4 NAT arkasında, IPv6 yok ❌ "yol bulunamadı" | ✅ hole punching (cone NAT) ya da relay |
| İki taraf da simetrik NAT / CGNAT ❌ | ✅ TURN relay, relay'de de port hopping |
| Oturum sırasında yol tamamen kesilirse: LAN acil durumu (seviye 1–2) | + sinyal kanalı üzerinden koordinasyon, relay'e geçiş, gerekirse yeni el sıkışma |

### Kapsam dışı

- **TCP ile NAT delme** (simultaneous open): güvenilir değil. WAN'da taşıma UDP'dir (K1, §9).
- **QUIC** (K2): mevcut ARQ + Noise yeterli; eklenmez.
- **UPnP / NAT-PMP / PCP** (§10.6): isteğe bağlı aday kaynağı; Faz 3 sonunda vakit kalırsa.
- **Store-and-forward** (iki taraf hiç aynı anda çevrimiçi değilken sunucuda şifreli bekletme): ayrı karar.

## 2. Temel kavramlar (kısa)

Ev modemi içerideki `192.168.1.5:5000`'i dışarıya `203.0.113.157:40000` olarak çıkarır (**eşleme**)
ve dışarıdan gelen paketi ancak belli koşullarda içeri alır (**filtreleme**).

| NAT davranışı | Karşı taraf bizim adresimizi nasıl öğrenir | Doğrudan yol |
|---|---|---|
| Port koruyan, uç noktadan bağımsız (dış port = yerel port) | Hesaplanan port zaten doğru | ✅ STUN bile gerekmez |
| Uç noktadan bağımsız (cone) | STUN ile öğrenilen dış adres, `HOP_ANNOUNCE` ile duyurulur | ✅ iki taraf aynı anda PROBE atınca |
| Simetrik, karşı taraf cone | Simetrik taraf cone tarafın adresine atar; cone taraf gelen PROBE'un kaynağını öğrenir (peer-reflexive) | ✅ çoğunlukla |
| İki taraf simetrik (çoğu CGNAT / mobil) | — | ❌ relay |

Filtreleme davranışı ölçülmez: iki taraf aynı anda gönderdiğinde en katı filtre de açılır.

## 3. Mimari değişiklikler

### 3.1 STUN (sans-io, `hop-core::stun`)

- RFC 8489 Binding isteği/cevabı, `XOR-MAPPED-ADDRESS`, `FINGERPRINT`; uzun süreli kimlik doğrulama
  (`MESSAGE-INTEGRITY`, MD5(kullanıcı:realm:şifre)) TURN için ortak.
- **Test vektörleri: RFC 5769** (resmî STUN örnek mesajları) + coturn'e karşı canlı test.
- **Yapıldı (3.1):** `hop_core::stun` (RFC 5769'un dört vektörü; uzun süreli kimlik örneği bayt bayt yeniden üretiliyor), `hop_net::stun::binding` (250 ms'den katlanan yeniden gönderme, yanlış kaynak/işlem kimliği yok sayılır), `stun` fuzz hedefi (1 dk, 21,5 milyon girdi). **İlk ölçüm:** ev modemi port koruyor (Mac `64455 → 64455`, Kali `37081 → 37081`, coturn'e ~15–20 ms).
- `hop-net`: aynı UDP soketinden STUN/TURN ve hop paketleri geçer. **Ayrıştırma kuralı:**
  - hop paketinin ilk baytı `01xxxxxx` (`0x40–0x7F`, §8.1), STUN mesajınınki `00xxxxxx` (`0x00–0x3F`)
    + magic cookie `0x2112A442`; ikisi karışmaz.
  - **TURN ChannelData'nın ilk baytı da `0x40–0x7F`** (kanal numarası `0x4000–0x7FFF`), yani hop
    paketiyle çakışır. Bu yüzden ayrım içerikle değil **kaynak adresle** yapılır: yapılandırılmış
    STUN/TURN sunucusundan gelen her paket STUN/ChannelData olarak, diğerleri hop paketi olarak
    işlenir. Kural birim testiyle sabitlenir.

### 3.2 NAT davranışı tespiti

Tek IP'li sunucuda (ikinci IP alınmadı) en önemli soru "simetrik mi?" sorusudur:

- hop-server'a **ikinci bir UDP portunda küçük bir STUN Binding cevaplayıcı** eklenir (öneri: `3480/udp`).
- İstemci aynı soketten coturn `3478`'e ve hop-server `3480`'e sorar; iki dış port farklıysa
  **port/adres bağımlı (simetrik)** eşleme. Aynıysa ve dış port = yerel port ise **port koruyan**.
- Sonuç ağ başına (yerel IP + ağ geçidi) önbelleğe alınır; ağ değişince yeniden ölçülür.
- **Yapıldı (3.2):** `hop_server::stun` (yalnızca Binding, IP başına 5/sn oran sınırı), `welcome` STUN adreslerini taşır, `hop_net::nat` (sınıflandırma + önbellek), `hop nat` tanılama komutu. VDS'de `3480/udp` açık (`HOP_STUN_LISTEN`, `HOP_STUN_ADDRS`). **Ölçüm (ev ağı):** Mac ve Kali'de iki porta da aynı dış adres, dış port = yerel port → port koruyan, uç noktadan bağımsız NAT.
- Kullanım: simetrikse adım başı STUN boşuna yapılmaz, relay adayı baştan hazırlanır; port koruyansa
  adım başı STUN atlanır (gizlilik, §5).

### 3.3 Oturumda adım başı yol (asıl iş, `hop-core::session`)

Bugün karşının adresi her adımda `peer_ip + port(n, karşı)` olarak hesaplanıyor; NAT arkasında yanlış.
Yeni yapı:

1. **PREPARE** (`start(n+1) − L`): yeni soket açılır; gerekirse (§3.2) STUN ile dış adresi öğrenilir.
2. `HOP_ANNOUNCE { step, adaylar, proto, config_id }` — aday listesi artık dolu: host v4/v6, srflx,
   (relay modunda) relay adresi. Mevcut yoldan gider; mevcut yol yoksa sinyal kanalından (§3.6).
3. **PUNCH:** karşının adaylarına PROBE (çekirdekte zaten var: `Frame::Probe/ProbeAck`, adım
   anahtarıyla şifreli). Doğrulanan ilk aday o adımın karşı adresi olur; 200 ms içinde daha öncelikli
   biri doğrulanırsa o. Beklenmeyen kaynaktan gelen doğrulanmış PROBE → peer-reflexive aday.
4. **SWITCH / geç hop / CLOSE:** mevcut make-before-break mantığı aynen.

**Yapıldı (3.4):**
- Çekirdek: yeni `CANDIDATES` kontrol mesajı (0x03); `Session::on_reflexive` (sürücü yeni yolun STUN adresini verir → aday mevcut yoldan gönderilir + `Output::LocalCandidates`), `Session::add_peer_candidates` (kontrol kanalından ya da uygulamanın sinyal kanalından gelen adaylar; henüz hazırlanmamış adım için saklanır). Adayla kurulan, doğrulanmamış ana yola 100 ms arayla PROBE; PROBE'a hazırlanan adımda aynı yoldan cevap. Aday gelmezse davranış bugünkü gibi (LAN/IPv6/port koruyan NAT değişmez).
- Sürücü: `spawn_with(.., DriverOptions { stun })` — her yeni ana UDP yolundan STUN (kayba karşı 3 deneme, cevap gelince iptal); cevaplar kaynak adresle ayrılır; `Event::LocalCandidates`.
- Benzetim sonuçları (`session::tests::candidates_matrix`):

  | Durum | 3.4 öncesi | 3.4 sonrası |
  |---|---|---|
  | cone ↔ cone (ör. telefon ↔ telefon) | ❌ | ✅ 5/5 |
  | cone (IP filtreli) ↔ simetrik | ❌ | ✅ 5/5 (prflx) |
  | cone (port kısıtlı) ↔ simetrik | ❌ | ❌ → relay (3.7); ICE'de de relay gerekir |
  | simetrik ↔ simetrik | ❌ | ❌ → relay (3.7) |

  Ayrıca: 20 adım boyunca her adımda yeni STUN ile 20/20; 150 ms tek yön gecikmede 8/8 (hazırlık süresi ≥ 2 sn).
- Gerçek soketlerle (`hop-net/tests/stun_driver.rs`): her adımda dış adres öğrenildi, yol başına tek STUN isteği, mesajlar kaybolmadı.
- **Mobil ölçüm (telefon hotspot, 2026-11-24):** CGNAT (yerel `10.223.x`, dış `198.51.100.146`), **cone** (iki porta aynı dış adres; üç ölçümde aynı), port korunmuyor, IPv6 yok. Yani telefon ↔ ev bugün de çalışır; telefon ↔ telefon 3.4 + 3.5 ile çalışacak.
- **3.5'e kalan:** adım 0'ın adayları sunucu üzerinden (çalışan yol yokken), CLI'nin NAT tespitine göre `DriverOptions { stun }` vermesi.

Sürücü (`hop-net::driver`) tarafında: soketler `peer_ip`'ye göre değil adayların ailesine göre açılır;
`Output::Transmit` hedefi oturumdan gelir (zaten öyle), STUN/TURN trafiği aynı soketten geçer.

LAN ve IPv6'da davranış değişmez: aday = hesaplanan port, PROBE hemen doğrulanır.

### 3.4 İlk bağlantı (2.7'deki rendezvous'un genişletilmesi)

**Yapıldı (3.5):**
- Oturum kurulumunda PROBE soketinin STUN (srflx) adresi de aday (`WanOptions::stun`). Bu olmadan NAT arkasındaki IPv4 için yalnızca özel IP duyuruluyordu ve iki ev arasında bile (IPv6 yoksa) kurulum başarısız oluyordu.
- **Sinyal bağı (`SignalLink`)**: oturum boyunca sunucu üzerinden açık kalan, oturum sırrından ayrı türetilen anahtarla (`HKDF(S, "hop/v2 signal link")`, `hop_core::probe::LinkKey`) şifreli kanal; her mesajda rastgele nonce (sıra bozulsa da açılır), gönderen AAD'de (yansıtma reddi). Kontrol mesajı taşır; şimdilik `CANDIDATES`, 3.8'de `EMERGENCY`.
- Adım 0'ın yerel adayları bağ üzerinden gider (henüz çalışan yol yok); bağdan gelen adaylar sürücüye `Command::PeerCandidates` ile verilir.
- CLI: sunucuya bağlanınca NAT türü ölçülür (süreçte 10 dk önbellek); STUN adresi kuruluma, cone NAT'ta `DriverOptions { stun }` sürücüye verilir.
- Gerçek NAT ↔ NAT denemesi ikinci bir NAT arkası cihaz gerektiriyor (3.10, #32).
- **Gerçek WAN denemesi (2026-11-24): Mac telefon hotspot'unda (CGNAT, cone) ↔ VDS'de geçici `hop` istemcisi (genel IP, UFW açık değil):** STUN adayı toplandı, iki tarafın PROBE'u CGNAT'ı ve VDS'nin durum tutan güvenlik duvarını deldi; 5/5 kurulum başarılı.
  - **Bulunan hata (K1 ihlali):** AUTO, NAT'lı WAN yolunda TCP seçebiliyordu (adım başı rastgele); TCP CGNAT'tan geçemediği için o adımlarda yol ölüyordu. Düzeltme: sunucu üzerinden kurulan oturumda TCP yalnızca karşı adres doğrudan erişilebilirse (`probe::is_direct_path`: özel/yerel IPv4, global IPv6). Bir taraf izin vermezse müzakere UDP'ye düşer; eski sürümle karşılıklı da çalışır.
  - Düzeltmeden sonra: 3 sn aralıkla 7 port değişimi boyunca 8/8 mesaj, hiç TCP adımı yok; önceki oturumun teslim edilemeyen mesajı yeni oturumda kendiliğinden teslim edildi (2.10).
  - İlk denemede bir kez "doğrudan yol bulunamadı" görüldü (log kayboldu); en olası neden kurulumdaki STUN isteğinin mobil ağda zaman aşımı. Süre 1,5 → 2,5 sn, öğrenilemezse uyarı.
  - Açık gözlem: karşının ölçtüğü kayıp ‰166 (büyük kısmı muhtemelen her adımın ilk paketleri, NAT açılana kadar); ARQ telafi etti. 3.9–3.10'da ölçülecek.

`CANDS` mesajına srflx (STUN) ve gerekirse relay adayı eklenir. Öncelik: IPv6 > LAN > srflx/prflx >
relay. Doğrudan yol `probe_timeout` içinde doğrulanmazsa relay'e düşülür (bugünkü "yol bulunamadı"
hatası yerine).

### 3.5 TURN relay ve relay'de hopping (`hop-core::turn`, sans-io)

- Allocate (401 → nonce/realm → yeniden), Refresh, CreatePermission, ChannelBind, ChannelData
  (4 baytlık başlık, düşük ek yük). Kimlik bilgisi `turn_credentials` (10 dk) süresi dolmadan
  yenilenir.
- **Relay'de hopping** (§10.5): her adımda yeni yerel soket + yeni allocation → relay portu da
  adım başı değişir. Eski allocation `lifetime=0` ile bırakılır. Make-before-break sırasında aynı anda
  2 (acil durumda 3) allocation olur; coturn `user-quota=4` yeterli, gerekirse 6'ya çıkarılır.
- Bir taraf relay, diğeri doğrudan olabilir (relay ↔ srflx); iki taraf da relay ise relay ↔ relay
  (coturn aynı IP'de iki relay portu arasında iletir; `denied-peer-ip` sunucunun kendi IP'sini
  engellemiyor, bilinçli).
- Sunucu yalnızca Noise ile şifrelenmiş hop paketlerini görür.

**Yapıldı (3.6):** `hop_core::turn::TurnClient` (sans-io): allocate (401 → REALM/NONCE → uzun süreli kimlikle), 438'de yeni nonce, izin, kanal, ChannelData ↔ Send/Data göstergesi, allocation/izin/kanal yenileme zamanlayıcıları, katlanan yeniden gönderim (4 deneme), release; cevapların `MESSAGE-INTEGRITY`'si doğrulanır. `hop_net::turn::TurnSocket` (tanılama/test yardımcısı). 9 birim testi (coturn benzeri sahte sunucu: tam akış, 403 izin, eski nonce, yanlış şifre, sessiz sunucu, yenilemeler, bozulmuş cevap, çerçeveleme) + `turn` fuzz hedefi (1 dk, 9,3 milyon girdi).
**Gerçek coturn (VDS), telefon hotspot'undan:** 3/3 — relay adresi 120–270 ms, kanal bağlandı, relay üzerinden iki yönde paket (toplam 0,4–0,65 sn).
**Ölçümden çıkan:** mobil CGNAT **cone eşleme + port kısıtlı filtreleme** yapıyor (yalnızca konuşulan IP:port'tan gelen geçiyor). Benzetimdeki "port kısıtlı cone" modeli gerçekle uyumlu; bu NAT ile simetrik bir karşı arasında relay gerekir.

**Yapıldı (3.7, 2026-11-24):**
- **Çekirdek:** `Session::set_relay` — ana yolun karşı adresi yalnızca adaydan (karşının o adımki relay adresi) ya da doğrulanmış paketten; o zamana kadar gönderim yok (relay sunucusunun rastgele portuna paket gitmez). LAN acil yolları relay'de istenmez (WAN acil durumu 3.8). `on_local_candidate` relay adayını `CANDIDATES` ile gönderir.
- **Sürücü:** `DriverOptions::relay` — her adımın ana soketi kendi allocation'ını alır, yol relay adresi gelince hazır olur; gönderimde ilk pakette izin + kanal, kanal bağlanana kadar Send göstergesi; adım kapanınca allocation bırakılır (ömür 0); `Command::RelayCredentials` ile kimlik yenileme (CLI süresinin yarısında yeniler).
- **Kurulum:** iki taraf adaylarına relay **yetenek işareti** koyar; başlatan `probe_timeout` içinde doğrudan yol bulamazsa ve karşı da işaretliyse SELECT'te relay seçer, iki taraf sunucudan kendi TURN kimlik bilgisini alır. Karşıda relay kapalıysa açık hata (`NoRelay`), sunucuda TURN yoksa da. `HOP_RELAY=0` kapatır, `HOP_FORCE_RELAY=1` tanılama için doğrudan yolu atlar.
- **Ön ölçüm:** VDS coturn iki relay portu arasında iki yönde iletiyor (relay ↔ relay, `live_relay_to_relay`).
- **Benzetim (`netsim` relay modeli, `relay_matrix`):** açık↔açık, ev↔ev, cone↔cone, **port kısıtlı cone↔simetrik, simetrik↔simetrik**, simetrik↔açık — hepsi 5/5 iki yönde, acil durum yok. 20 adım (15 ms) ve 8 adım (150 ms): kayıpsız, relay adresi her adımda farklı. Eşzamanlı allocation en çok taraf başına 3 (önceki + mevcut + sonraki) → coturn `user-quota=4` yeterli, değişiklik gerekmedi.
- **Sürücü testi (`relay_driver.rs`, sahte TURN, gerçek soketler):** 9 sn'de 6 farklı relay adresi, mesajlar iki yönde, 12 allocation'ın 6'sı bırakıldı (kalanlar açık adımlar).
- **Gerçek deneme (Mac telefon hotspot'u, CGNAT ↔ VDS'de geçici istemci, `HOP_FORCE_RELAY=1`, 3 sn aralık):** relay modunda kuruldu; 8/8 mesaj, 9 adımda 9 farklı relay portu, RTT ~75 ms, karşının ölçtüğü kayıp ‰0, uyarı yok.
- **Not:** relay port aralığı 49160–49200 (41 port); oturum başına ~6 port → aynı anda ~6 relay oturumu. Gerekirse aralık genişletilir (VDS değişikliği, onayla).

### 3.6 Sinyal kanalının oturum boyunca açık tutulması

Bugün `SignalingChannel` oturum kurulunca atılıyor. Faz 3'te oturumla birlikte yaşar:

- **Acil durum (#30, §12 WAN):** doğrudan yol sessizleşince `EMERGENCY { step, level, adaylar }`
  sinyalden gider; karşı taraf beklemeden aynı seviyeye geçer. Seviye 3 = relay.
- `HOP_ANNOUNCE` mevcut yol yoksa sinyalden gider.
- Oturum tamamen ölürse (uyku, ağ değişimi) **otomatik yeniden el sıkışma** (yeni IK) ve kuyruktaki
  mesajların teslimi (2.10 altyapısı).
- Ağ değişimi (Wi-Fi → mobil): yerel adresler değişince adaylar yeniden toplanır, sinyalden duyurulur.

**Yapıldı (3.8, 2026-11-24):** WAN acil durumu (`Session::set_signal`, `handle_signal`, `upgrade_to_relay`; `Output::Signal / RefreshCandidates / NeedRelay`), sürücüde sinyal komutları, acil durumda yeniden STUN (`DriverOptions::stun_server`) ve oturum ortasında relay'e yükselme (`Command::EnableRelay`: açık ana soketler allocation alır), CLI'de `WanCtl` (sinyal bağı, relay kimlik bilgisi alma ve yenileme). Ayrıntı protocol-v2 §12.
- **Benzetim:** ağ değişimi (A'nın dış IP'si değişir, cone kalır): sinyal bağı olmadan 3/11 mesaj (oturum ölür), sinyalle 11/11, relay gerekmez, 16 sinyal mesajı. Yeni ağ simetrik (karşı port kısıtlı cone): 11/11, iki taraf relay'e yükselir, relay'de port değişmeye devam eder. Sağlıklı oturumda sinyal trafiği 0.
- **Sürücü (gerçek soketler, sahte TURN):** adım 3'ten itibaren ana ve acil yollar engelli (`HOP_DEBUG_BLOCK_STEPS` + yeni `HOP_DEBUG_BLOCK_EMERGENCY=1`): iki taraf relay'e yükseldi, 20/21 mesaj (sonuncusu test bitiminde yolda).
- **Gerçek deneme (2026-11-24, Mac telefon hotspot'u ↔ VDS'de geçici istemci, 3 sn aralık, adım 4'ten itibaren iki tarafta ana + acil yollar engelli):** m1–m4 doğrudan; sessizlik → iki tarafta seviye 1 (sinyalden aday) → 6 sn sonra seviye 3, iki taraf gerçek coturn'den allocation aldı; m5–m14 relay üzerinden, relay'de RTT 57–61 ms, kayıp ‰0, oturum düzgün kapandı (14/14). Mac ↔ Mac (iki CLI, gerçek sunucu + coturn) aynı sonuç.
  - İlk denemede Mac tarafı ~12 sn sonra durdu (VDS sürdü); aynı anda test betiğinin 75 sn'lik `sleep` zamanlayıcısı da 9 dk çalışmadı ve logda ~4,5 dk'lık boşluklar var → büyük olasılıkla Mac uyku/askıya alma; iki tekrarda görülmedi. Takılan m12–m14 sonraki oturumda çevrimdışı kuyruktan teslim edildi (2.10). Uzun gerçek testlerde `caffeinate -i` kullanılacak.
- **Kalan (3.8'den sonraya):** oturum tamamen ölürse (uyku, uzun kesinti) otomatik yeniden el sıkışma; ağ değişiminin işletim sisteminden algılanması (şimdi sessizlikle algılanıyor); relay'den doğrudan yola geri dönüş; `HOP_ANNOUNCE`'un sinyalden gitmesi.

### 3.7 Taşıma

WAN yollarında (srflx, prflx, relay) **yalnızca UDP**. AUTO, TCP'yi yalnızca iki tarafın doğrudan
eriştiği yollarda (LAN, global IPv6) seçebilir — bugünkü kural (§11.1) aday türüne bağlanır.

## 4. Sunucu tarafı değişiklikler (VDS — her biri ayrıca onaya sunulacak)

- hop-server: `3480/udp` STUN Binding cevaplayıcı (+ UFW kuralı) — **yapıldı (3.2)**.
- coturn: gerekirse `user-quota` 4 → 6.
- Değişiklik yok: hop-server protokolü (sinyal blob'ları zaten opak).

## 5. Güvenlik ve gizlilik

- **Adım başı STUN = sunucu her adımın dış portunu görür.** Port koruyan NAT'ta atlanır; cone NAT'ta
  gerekli (yoksa karşı taraf portu bilemez). Bu, hopping'in "port tahmin edilemez" özelliğini yol
  dışı saldırgana karşı korur ama sunucuya karşı korumaz; tehdit modelinde sunucu zaten bağlantı
  meta verisini görür (§3).
- PROBE'lar adım anahtarıyla doğrulanır; yanlış adrese PROBE_ACK gitmez, amplifikasyon yok.
- TURN relay içeriği göremez; kimlik bilgisi yalnızca arkadaşı olan hesaba ve 10 dk için verilir.
- STUN cevapları kimliksizdir (sahte cevap → yanlış aday); yanlış aday PROBE ile doğrulanamadığı için
  zarar yok, en fazla gecikme.

## 6. Test stratejisi

1. **Birim:** STUN/TURN kodlayıcıları (RFC 5769 vektörleri, bozuk girdi), fuzz hedefleri (`stun`,
   `turn`, `hop_announce` adayları).
2. **Deterministik NAT benzetimi (yeni, sans-io) — yapıldı (3.3, `hop_core::netsim`):** eşleme (port koruyan / cone / IP'ye bağlı / simetrik) × filtreleme (açık / IP / IP:port), eşleme zaman aşımı, hairpin yok, STUN sunucuları. Kendi testleri: STUN'dan görünen eşlemeler, filtre kuralları, eşzamanlı gönderimle delik açma, zaman aşımı. **Bugünkü oturumun temel çizgisi** (`session::tests::baseline_matrix_today`, her adımda bir mesaj, 5 adım):

   | Durum | Bugün | Beklenen |
   |---|---|---|
   | açık ↔ açık, ev ↔ ev, ev ↔ açık | ✅ 5/5 | ✅ |
   | cone ↔ ev, simetrik ↔ ev | ✅ 5/5 (prflx sayesinde) | ✅ |
   | cone ↔ cone | ❌ 0/5, 24 acil durum | ✅ 3.4 (srflx + PROBE) |
   | cone ↔ simetrik | ❌ 0/5 | ✅ 3.4 (prflx) |
   | simetrik ↔ simetrik | ❌ 0/5 | ✅ 3.7 (relay) |

   **Çıkarım:** taraflardan biri port koruyorsa bugünkü kod zaten çalışıyor. Port koruyan taraf hesaplanan doğru porta ulaşıyor; öbür taraf gerçek adresi cevaptan öğreniyor. 3.4'ün asıl hedefi, iki tarafta da port korunmayan durumlar.
   Benzetimin ilk tanımı: test içinde bellekte çalışan bir NAT modeli
   (port koruyan / cone / simetrik × filtreleme) iki `Session` arasına konur. Her senaryo
   milisaniyeler içinde, root gerektirmeden ve CI'da çalışır. Beklenen yol (doğrudan / prflx / relay)
   doğrulanır. Asıl güvence bu katmanda.
3. **Gerçek NAT matrisi (#31):** Linux network namespace + iptables/nftables (MASQUERADE, `--random`
   ile simetrik) + `tc netem` (gecikme/kayıp). **GitHub Actions'ta** çalışır (runner'da şifresiz sudo
   var); Kali'de çalıştırmak root gerektirir (kullanıcı kendisi `sudo` ile başlatır).

   **Yapıldı (3.9, 2026-11-24):** `tests/netns/nat-matrix.sh` + `.github/workflows/netns.yml` (her `main` push'unda, ~4 dk). Topoloji: köprülü "internet" ns, sunucu ns'de gerçek `hop-server` (443 + STUN 3480) ve coturn (3478, relay 49160–49200), iki istemci ayrı NAT router ns'lerinin arkasında; her bacakta 20 ms netem. NAT türleri: `open` (NAT yok), `home` (MASQUERADE: port korur, uçtan bağımsız eşleme, **IP:port'a bağlı filtre**), `sym` (`--random-fully`). Gerçek `hop` CLI'leri konuşur (B `online`, A `connect`, 8 mesaj, 3 sn aralık). İlk yeşil sonuç:

   | Senaryo | Kurulum | Sonradan | Mesaj |
   |---|---|---|---|
   | açık ↔ ev | doğrudan | — | 8/8 |
   | ev ↔ ev | doğrudan | — | 8/8 |
   | ev ↔ simetrik | relay | — | 8/8 |
   | simetrik ↔ simetrik | relay | — | 8/8 |
   | ev ↔ ev, A oturum ortasında simetriğe geçer (eşlemeler silinir) | doğrudan | relay'e yükseldi (3.8) | 8/8 |

   **Benzetimden farkı:** benzetimdeki `home` IP'ye bağlı filtreliyor, bu yüzden "simetrik ↔ ev" orada doğrudan çalışıyor; Linux MASQUERADE IP:port'a bağlı filtrelediği için gerçekte relay gerekiyor (simetrik tarafın gerçek portu bilinemiyor). Ev router'ları ikisini de yapabilir; iki durumda da bağlantı kuruluyor. Yerelde: `sudo tests/netns/nat-matrix.sh target/release [open-home home-home home-sym sym-sym change]` (Linux, root, `coturn` + `conntrack` kurulu).
4. **Gerçek WAN (#32):** ev Wi-Fi ↔ telefondan paylaşılan mobil veri (çoğunlukla CGNAT). Senin
   katılımın gerekir: Mac telefona bağlanır, Kali evde kalır. Ölçülecekler: hangi yol seçildi, kurulum
   süresi, RTT, adım geçişlerinde kayıp, relay'de bant genişliği.

   **Yapıldı (3.10, 2026-11-25):** Kali evde (ev NAT'ı: port koruyan, IPv6 var), Mac telefon hotspot'unda (CGNAT, cone, IPv6 yok), 3 sn aralık. Her ölçüm: 3 sn arayla 20 mesaj + hızlı 200 × 1 KB.

   | Ölçüm | Yol | Kurulum | RTT | 20 mesaj | 200 × 1 KB | Kayıp |
   |---|---|---|---|---|---|---|
   | Ev LAN (karşılaştırma) | IPv6 doğrudan | 0,28 sn | 11–32 ms | 20/20 | 0,12 sn | ‰0 |
   | **Hotspot (CGNAT) ↔ ev** | **doğrudan (UDP delme)** | 0,88 sn | 52–62 ms | 20/20 | 0,38 sn (~4 Mbit/sn) | ‰0 |
   | Hotspot ↔ ev, relay (zorlanmış) | coturn | 0,77 sn | 67–84 ms | 20/20 | 0,59 sn (~2,7 Mbit/sn) | ‰0 |
   | Ev ağından relay (zorlanmış) | coturn | 0,25 sn | 37–60 ms | 20/20 | 0,26 sn | ‰0 |

   - İlk gerçek NAT ↔ NAT: 30 adım, hepsi UDP (K1 tuttu), acil durum yok. Daha önce gözlenen ‰166 kayıp tekrarlanmadı (K1 düzeltmesinden önceki sürüme, NAT'lı yolda TCP adımlarına aitti).
   - Mesaj gecikmesi iki makinenin saatiyle ölçüldü (saat farkı onlarca ms); esas ölçü RTT. Bant genişliği kaba: sınırı ARQ penceresi belirliyor.
   - CGNAT'ın dış IP'si gün içinde değişti (178.243… → 178.241…); ikincisinde kurulumda doğrudan yol bazen 5 sn'de bulunamadı ve oturum kendiliğinden relay ile açıldı (3.7 tasarlandığı gibi).
   - **Gerçek ağ değişimi (oturum ortasında Wi‑Fi → hotspot, 10 dk oturum):** IPv6/LAN yolu kayboldu → sessizlik → sinyal bağlantısı sınanıp yeni ağdan yeniden kuruldu (4 sn) → relay'e yükselme, IPv6 soketlerin yerine IPv4 → **~6,5 sn sonra yol geri geldi**; oturum relay'de 82 adım daha sürdü. **200/200 mesaj**, yalnızca geçiş anındaki 2 mesaj 4–7 sn gecikti. Kısa Wi‑Fi kopmaları (1–3 sn) da kapanmadan atlatıldı.
   - **Bu denemelerin bulduğu ve düzeltilen üç hata** (her biri önce testle yeniden üretildi):
     1. Relay allocation reddi (486 kota: eski ağın bırakılamayan allocation'ları) oturumu kapatıyordu → artık `RelayFailed`, yeni TURN kimlik bilgisiyle (yeni kota) yeniden deneme (`relay_quota_rejection_recovers_with_fresh_credentials`).
     2. Sinyal bağlantısı ağ değişiminde sessizce ölüyor, ancak 25 sn'lik ping'de fark ediliyordu → `SignalClient::check`: sessizlikte/relay reddinde 3 sn'lik sınama, cevap yoksa hemen yeniden bağlanma (`check_detects_silently_dead_connection`).
     3. IPv6 ile kurulmuş oturum IPv4 TURN'e yükselemiyordu (soketler IPv6) → relay modunda ana soketler sunucunun ailesinde, yükselmede uymayan soketler değiştirilir (`ipv6_session_upgrades_to_ipv4_relay`; düzeltme kapalıyken başarısız olduğu doğrulandı).
   - Linux test turu (Kali): 250 test geçti, clippy temiz (3.4–3.9 commit'leri).
   - Ağ değişimini `networksetup` ile otomatikleştirme denendi; macOS şifresiz katılmayı reddetti (-3900), geçişler elle yapıldı.
5. **Benchmark:** WAN'da doğrudan / relay RTT ve hopping sırasında kayıp; v1 ile karşılaştırma
   (BENCHMARK.md'ye ek).

## 7. İş listesi (panoya işlenecek)

| # | İş | Issue | Bağımlılık | Kaba süre |
|---|---|---|---|---|
| 3.1 ✅ | STUN kodlayıcı (sans-io) + RFC 5769 vektörleri + hop-net istemcisi | #27 | — | 1 gün |
| 3.2 ✅ | hop-server ikinci port STUN cevaplayıcı; NAT davranışı tespiti ve önbelleği | #27 | 3.1 | 1 gün |
| 3.3 ✅ | Bellekte NAT benzetimi (test altyapısı) | #49 | — | 1 gün |
| 3.4 ✅ | Oturumda adım başı adaylar (`CANDIDATES`), yol başına karşı adres, PROBE doğrulama, prflx; sürücüde adım başı STUN | #28 | 3.1, 3.3 | 3 gün |
| 3.5 ✅ | İlk bağlantıda srflx adayları ve hole punching (rendezvous), sinyal bağı | #28 | 3.2, 3.4 | 1 gün |
| 3.6 ✅ | TURN istemcisi (sans-io): allocate/refresh/permission/channel | #29 | 3.1 | 2 gün |
| 3.7 ✅ | Relay modunda hopping + ilk bağlantıda relay'e düşme | #29 | 3.4, 3.6 | 2 gün |
| 3.8 ✅ | Sinyal kanalı oturumda: WAN acil durumu, relay'e yükselme, yeniden el sıkışma, ağ değişimi | #30 | 3.7 | 2 gün |
| 3.9 ✅ | netns NAT matrisi (CI) | #31 | 3.7 | 1,5 gün |
| 3.10 ✅ | Gerçek WAN testi (ev ↔ mobil) + WAN benchmark + dokümanlar | #32 | hepsi | 1 gün |

**Kaba toplam:** ~15 iş günü. Takvim değil, sıralama ve büyüklük tahmini. En riskli parça 3.4
(çekirdekte yol yönetimi); 3.3 onu güvenle değiştirebilmek için önce gelir.

## 8. Riskler

| Risk | Etki | Önlem |
|---|---|---|
| Adım başı yeni soket + STUN + PROBE, kısa `interval`'da (ör. 2 sn) yetişmeyebilir | Geç hop'lar, gecikme | `L` (hazırlık süresi) WAN'da büyütülür; NAT tipine göre STUN atlanır; WAN'da önerilen en kısa aralık ölçülüp belgelenir |
| Relay'de adım başı allocation | coturn yükü, kota | Eski allocation hemen bırakılır; kota ölçülür; gerekirse relay modunda daha uzun aralık |
| CGNAT'ta hole punching neredeyse hiç tutmaz | Çoğu mobil bağlantı relay'e düşer | Beklenen davranış; IPv6 varsa (çoğu mobil operatör verir) IPv6 önce denenir |
| STUN/hop paketlerinin aynı sokette karışması | Yanlış ayrıştırma | Ayırt etme kuralı 3.1'de testle sabitlenir |
| NAT benzetimi gerçeği tam yansıtmaz | Sahada sürpriz | netns matrisi (#31) ve gerçek WAN testi (#32) ile kapatılır |

## 9. Kararlar (#36)

Faz 2'de ertelenen kararlardan üçü Faz 3'ü doğrudan etkiliyordu. **K1–K3 aşağıdaki önerilerle kabul edildi (2026-11-24).**

| Karar | Öneri | Neden |
|---|---|---|
| **K1** TCP kalsın mı? | **Kalsın, yalnızca doğrudan yolda** (LAN, global IPv6). WAN/relay'de UDP. | NAT'ta TCP delme güvenilir değil; doğrudan yolda TCP, UDP'nin engellendiği ağlarda işe yarıyor |
| **K2** QUIC? | **Hayır** | Noise + ARQ zaten şifreli ve güvenilir; QUIC ikinci bir şifreleme katmanı ve büyük bağımlılık getirir, hopping ile uyumu zor |
| **K3** Adım başı STUN | **NAT tipine göre**: port koruyanda atla, cone'da yap, simetrikte yapma (relay/prflx) | Hem gizlilik hem gereksiz trafik; tespit (3.2) bunu mümkün kılıyor |

K4 (kapalı sunucu), K5 (kendinden imzalı sertifika + sabitleme) ve K6 (repo özel) Faz 3'ü etkilemiyor;
bugünkü hâlleriyle kalabilir.
