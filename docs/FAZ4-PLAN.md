# Faz 4 Planı — Masaüstü uygulaması (Tauri 2) ve QR ile eşleştirme

> Durum: **taslak** (2026-11-25). Faz 3 (WAN) tamamlandı; bu belge Faz 4'ün kapsamını, tasarımını ve
> iş sırasını tanımlar. Spec: [protocol-v2.md](protocol-v2.md) §4.2 (eşleştirme), §15 (yerel
> arayüz), §16 (platform notları). İlgili kayıtlar: #33 (Tauri), #26 (QR).

## 1. Amaç

Bugün her şey `hop` komut satırından yapılıyor. Faz 4 sonunda sistemi teknik olmayan biri de
kullanabilmeli: uygulamayı açar, hesap açar, arkadaşını QR ile ekler, mesajlaşır. Port hopping,
doğrudan/relay yol ve şifreleme arka planda kendiliğinden çalışır; isteyen canlı olarak görür.

| Bugün (Faz 3 sonu) | Faz 4 sonunda |
|---|---|
| Yalnızca CLI (`hop online`, `hop connect`, `hop send`…) | macOS ve Linux masaüstü uygulaması (Windows: karar K8) |
| Aynı anda tek sohbet | Birden çok kişiyle aynı anda oturum, arka planda bekleme |
| Arkadaş ekleme: nickname + elle güvenlik numarası karşılaştırma | + QR ile eşleştirme (tek adımda doğrulanmış kişi) |
| Durum bilgisi log satırlarında | Bağlantı paneli: yol (IPv6/LAN/doğrudan/relay), RTT, kayıp, adım ve port değişimi canlı |
| Bildirim yok | Sistem bildirimi, tepsi simgesi, pencere kapansa da çevrimiçi kalma |
| Uyku/uyanmada oturum boşta kalma süresiyle ölür | Uyanınca ve ağ değişince kendiliğinden yeniden bağlanma |

### Kapsam dışı

- **Mobil** (Android, FCM, iOS): Faz 5. Ancak 4.1'de yazılan uygulama çekirdeği mobilde de
  kullanılacak şekilde tasarlanır (Tauri 2 mobil ya da yerel kabuk, Faz 5'te karar).
- **Dosya/ses/görüntü aktarımı**: yalnızca metin mesajı. Dosya aktarımı ayrı bir faz konusu.
- **Grup sohbeti**: yok (protokol iki taraflı).
- **Birden çok cihaz aynı hesapta**: yok (bir hesap = bir kimlik = bir cihaz; §4).

## 2. Mimari

### 2.1 Bugünkü durum

Uygulama mantığının önemli bir kısmı `hop-cli` içinde: kişi deposu ve güven (TOFU, güvenlik
numarası; `store.rs`), çevrimdışı kuyruk ve makbuzlar (`messages.rs`), sunucu işlemleri,
oturum kurma, sinyal bağı ve relay yönetimi (`remote.rs`, `WanCtl`), sohbet döngüsü
(`main.rs: run_chat / chat_loop`). Bunlar stdin/stdout'a bağlı ve aynı anda tek oturum varsayıyor.
Masaüstü uygulaması bunları kopyalamamalı.

### 2.2 Hedef yapı

```
 hop-core   (sans-io protokol)          ← değişmez
 hop-net    (tokio: sürücü, sinyal, rendezvous, STUN/TURN)  ← değişmez
 hop-app    (YENİ: uygulama çekirdeği, arayüzden bağımsız)
   ├─ Store     kimlik, kişiler, güven, ayarlar (store.rs taşınır)
   ├─ Mailbox   kuyruk, gelen kutusu, makbuzlar (messages.rs taşınır)
   └─ Node      tek "çevrimiçi düğüm":
                  sinyal istemcisi + rendezvous + varlık bilgisi
                  kişi başına en fazla bir oturum (HashMap<PeerId, SessionHandle>)
                  gelen bağlantıları kabul, kuyruktakileri teslim, relay/kimlik yenileme
                  komut: send, connect, add_friend, accept, pair_qr, set_mode …
                  olay akışı: NodeEvent (mesaj, makbuz, oturum durumu, arkadaş isteği …)
 hop-cli    → hop-app'in ince bir kabuğu (davranış aynı kalır, testler korunur)
 hop-desktop (YENİ: Tauri 2) → hop-app + arayüz
```

`Node` tek bir tokio görevi olarak çalışır; arayüz ona komut gönderir ve olay akışını dinler. CLI
`hop online` aslında bir `Node` + metin arayüzü olur. Aynı çekirdek Faz 5'te mobilde kullanılır.

### 2.3 Masaüstü kabuğu (§15)

- **Tauri 2**, HTTP sunucusu yok: arayüz ↔ çekirdek yalnızca Tauri IPC (`invoke` komutları +
  `emit` olayları).
- Arayüz dosyaları ikiliye gömülür; dosya sisteminden dosya sunulmaz (v1'deki path traversal
  açığının kalıcı çözümü).
- **Sıkı CSP**: `default-src 'self'`, satır içi betik yok, uzak kaynak yok.
- **Tauri yetenekleri (capabilities) en az**: dosya sistemi, kabuk, HTTP eklentileri kapalı.
  Yalnızca bildirim, tepsi, pano (QR bağlantısını kopyalama) açık.
- **Mesaj metni asla HTML olarak eklenmez** (`textContent`); v1 betiğindeki `innerHTML` kullanımları
  taşınmaz.
- Gizli anahtar arayüze hiç gelmez; arayüz yalnızca PeerId, güvenlik numarası ve QR görür.
- Tek örnek (single instance): ikinci açılış var olan pencereyi öne getirir (aynı kimlikle iki
  `Node` sunucuda birbirini düşürürdü).

### 2.4 Arayüz

v1'in görsel tasarımı (koyu tema, "MTD Secure" görünümü, port değişimi animasyonu) korunur; kod
sıfırdan yazılır (v1 betiği tek sohbet ve HTTP API'ye göre yazılmış). Teknoloji: karar K7.

Ekranlar:

1. **Başlangıç (ilk açılış):** kimlik oluştur (anahtar deposu otomatik: macOS Keychain / Linux
   Secret Service), sunucu (varsayılan: VDS, parmak izi gömülü), davet kodu ile hesap aç, nickname.
2. **Sohbetler:** sol tarafta kişiler (çevrimiçi/çevrimdışı, doğrulanmış rozeti, okunmamış sayısı),
   sağda mesajlar; durumlar ⏳ (kuyrukta) ✓ (gönderildi) ✓✓ (teslim edildi). Çevrimdışı kişiye
   yazılan mesaj kuyruğa girer, karşı çevrimiçi olunca kendiliğinden gider (2.10).
3. **Arkadaş ekle:** nickname ile ara → istek; ya da **QR** (4.4). Gelen istekler listesi.
4. **Kişi ayrıntısı:** güvenlik numarası (25 hane), "doğrulandı" işaretleme, anahtar değişikliği
   uyarısı (`KeyChanged`, 2.8) — bu durumda gönderim engellenir, kullanıcı onaylar.
5. **Bağlantı paneli (sohbet içinde açılır):** yol türü (IPv6 / LAN / doğrudan UDP / relay), NAT
   türü, RTT, kayıp ‰, taşıma (UDP/TCP), mevcut adım ve yerel/karşı port — her adımda canlı
   güncellenir (projenin "görünen" yüzü; v1 sunumundaki port değişimi animasyonu burada).
6. **Ayarlar:** taşıma modu (AUTO/UDP/TCP), port aralığı, adım aralığı, anahtar deposu, sunucu,
   açılışta başlat, bildirimler, hata ayıklama logu.

## 3. Görevler

| # | Görev | Kayıt | Bağımlılık | Tahmin |
|---|---|---|---|---|
| 4.1 ✅ | `hop-app` çekirdeği: Store/Mailbox taşıma, çok oturumlu `Node`, komut/olay API'si; CLI'nin buna geçişi (davranış aynı, tüm testler geçer) | yeni | — | 3 gün |
| 4.2 ✅ | Uyku/uyanma ve ağ değişimi: işletim sisteminden algılama (macOS/Linux), anında sinyal sınaması + acil durum; oturum tamamen ölürse **otomatik yeniden el sıkışma** (Faz 3'ten kalan) | yeni | 4.1 | 2 gün |
| 4.3 ✅ | Tauri 2 kabuğu (`hop-desktop`): IPC komutları/olayları, CSP, yetenekler, tek örnek, tepsi, bildirim | #33 | 4.1 | 2 gün |
| 4.4 ✅ | QR ile eşleştirme: `hop2://pair` URI, QR üretme, bağlantıyı yapıştırma / görüntüden okuma, tek kullanımlık token, doğrulanmış kişi | #26 | 4.1 | 2 gün |
| 4.5 ✅ | Arayüz: 6 ekran (§2.4), v1 tasarımı, erişilebilirlik (klavye, kontrast), Türkçe metinler | #54 | 4.3 | 4 gün |
| 4.6 ✅ | Paketleme ve CI: macOS `.dmg` (Apple Silicon + Intel), Linux `.AppImage` + `.deb`; GitHub Actions'ta derleme; imzalama kararı K9 | yeni | 4.3 | 1,5 gün |
| 4.7 ✅ | Testler + gerçek deneme (Mac uygulaması ↔ Kali uygulaması, Mac ↔ CLI) + dokümanlar | yeni | hepsi | 1,5 gün |

Toplam ≈ 16 iş günü. Sıra: 4.1 → (4.2, 4.3, 4.4 paralel olabilir) → 4.5 → 4.6 → 4.7.

### 4.1 `hop-app` çekirdeği (ayrıntı)

**Yapıldı (2026-11-25, #50):**
- Yeni `crates/hop-app`: `store` ve `messages` CLI'den taşındı (anahtar zinciri arayüzü `Send + Sync`, `Store` artık görevler arasında kullanılabilir); `wan` (sunucuya bağlanma, kimlik sabitleme, NAT planı, `Wan`, `WanCtl` — ekrana yazmak yerine `WanNotice` bildirir); `chat` (tek oturum yürütücü: `SessionCtl` komutları, `SessionEvent` olayları; mesaj/makbuz/kuyruk mantığı); `node` (çok oturumlu düğüm).
- `Node`: kişi başına tek oturum; gelen bağlantıyı kabul (kişi listesinde olmayan reddedilir); arkadaş çevrimiçi olunca kuyruktakini teslim; `send` açık oturum varsa ondan, yoksa kuyruğa; karşılıklı aynı anda bağlanmada büyük `peer_id` geri çekilir.
- **Bulunan yarış (testle):** karşılıklı bağlanmada küçük tarafın "meşgul" reddi, büyük tarafa küçük tarafın kendi isteğinden önce ulaşırsa büyük taraf "kurulamadı" diyordu (5 tekrarda 1). Artık geri çekilen taraf "meşgul" alınca 10 sn karşının bağlantısını bekler; 15 tekrarda 0 hata.
- CLI: `online`, `send`, sunucu üzerinden `connect` artık `Node` ile; LAN `listen`/`connect host` `chat` ile; ekran metinleri `ui.rs`'de (eskisiyle aynı). `hop online` aynı anda birden çok oturum tutar; klavye son açılan sohbete gider.
- Testler: `hop-app/tests/node.rs` (bir düğüm iki kişiyle aynı anda; karşılıklı aynı anda bağlanma; çevrimiçi olunca kuyruk teslimi + makbuz; yabancı reddi), mevcut CLI testleri değişmeden geçti, NAT matrisi (CI) yeşil, Mac 257 test.
- Gerçek deneme (VDS sunucusu, Mac ↔ Kali): `hop send` ✓✓; Kali'de tek `hop online` Mac'teki iki hesapla **aynı anda iki oturum** yürüttü, 16/16 mesaj doğru kişiye, IPv6 doğrudan, RTT 14–30 ms, kayıp ‰0.
- Kalan (sonraki görevlerde): boşta oturum kapatma süresi ayarı ve hesap silme (4.2/4.3 sırasında); masaüstü olay adlarının sabitlenmesi (IPC sözleşmesi, 4.3).

- `Store`, `Contact`, `Trust`, `KeyChanged`, `Mailbox`, `AppMsg` işleme `hop-cli`'den taşınır.
- `Node::start(store, opts) -> (NodeHandle, Receiver<NodeEvent>)`:
  - komutlar: `send(peer, text)`, `connect(peer)`, `disconnect(peer)`, `find(nick)`,
    `request(nick)`, `respond(peer, accept)`, `verify(peer)`, `pair_offer()`, `pair_accept(uri)`,
    `set_config(...)`, `status(peer)`;
  - olaylar: `Message{peer, id, text, at}`, `Receipt{peer, id, status}`, `SessionUp/Down{peer, path}`,
    `PathUpdate{peer, step, transport, local_port, peer_port, rtt, loss, kind}`,
    `FriendRequest`, `FriendAdded`, `Presence`, `KeyChanged`, `ServerState`.
- Kişi başına en fazla bir oturum; iki taraf aynı anda bağlanırsa bugünkü "büyük PeerId geri
  çekilir" kuralı.
- Mesaj gönderilirken oturum yoksa: kuyruğa al + karşı çevrimiçiyse bağlan (bugünkü `hop send` /
  `online` davranışı birleşir).
- Boşta oturum kapatma: N dakika mesajlaşılmazsa oturum kapanır (pil, sunucu/relay yükü); yeni
  mesajda yeniden kurulur. Süre ayarlanabilir (varsayılan 10 dk).
- Testler: mevcut CLI entegrasyon testleri `hop-app` düzeyine taşınır; iki `Node` arasında
  çok oturum, eşzamanlı bağlanma, kuyruk/makbuz, anahtar değişimi testleri.

### 4.2 Uyku/uyanma ve ağ değişimi (ayrıntı)

**Yapıldı (2026-11-25, #51):**
- **Algılama (`hop_app::netwatch`), platforma özel API yerine taşınabilir yoklama** (macOS ve Linux'ta aynı kod; plandan sapma): 2 sn'de bir varsayılan çıkış adresleri (`local_ips`, paket göndermez) → değişirse `Addresses`; duvar saati monoton saatten ≥ 5 sn fazla ilerlediyse (monoton saat uykuda durur) → `Woke`. Bildirim API'si olan kabuk (masaüstü) aynı olayları `Node::network_changed` ile de verebilir.
- **Ağ değişince:** sinyal bağlantısı 3 sn'de sınanır; her oturuma `Session::network_changed`: 3 heartbeat boyunca sessizlik 1,5 heartbeat'te acil durum sayılır (pakete bağlı kapanmaz: değişiklik anında yolda kalan paketler yanıltıyordu, testle bulundu) ve dış adres yeniden öğrenilir. Benzetim: acil durum 1505 → 755 ms; sağlam yolda yanlış alarm yok.
- **Uyanınca:** sohbetler kapatılır (uykuda adım çizelgesi karşıdan kaymıştır) ve yeni el sıkışmayla kurulur.
- **Kopan sohbetin yeniden kurulması:** boşta kalma / port / süre sebebiyle kapanan sohbet (kullanıcı ya da karşı kapattıysa değil) 1, 2, 4… 30 sn arayla, en çok 8 sayılan denemeyle yeniden kurulur. Yerel sebepli hatalar (ağ yok, sunucuya bağlı değil) sayılmaz; ağ değişince, sunucu bağlantısı geri gelince ya da karşı çevrimiçi olunca bekleyen yeniden kurma hemen denenir. Bu sırada ayrı "kuyruk teslimi" bağlantısı açılmaz (yeniden kurulan oturum kuyruğu gönderir). CLI `connect` sohbeti yeni oturumla sürer; kopukken yazılanlar kuyruğa girer.
- **Gerçek denemenin bulduğu hata (ilk Wi‑Fi kesintisi):** ağ yokken her deneme anında "yerel adres yok" ile bitip sayılıyor, kesintide yazılan her mesaj ayrıca teslim bağlantısı açıp sayacı ilerletiyor ve üst üste binen zamanlayıcılar yüzünden 8 deneme saniyeler içinde tükeniyordu; Wi‑Fi gelince de yeniden denenmiyordu. Düzeltme yukarıdaki kurallar (zamanlayıcı kuşağı, yerel hataların sayılmaması, geri gelişte tetikleme).
- **Gerçek deneme (Mac → Kali, VDS sunucusu, Wi‑Fi ~80 sn kapalı):** kesinti anında algılandı (adresler boş), sinyal bağlantısı 3 sn'de ölü bulundu, oturum 30 sn sonra kapandı, ilk deneme yerel hata olarak sayılmadı; **Wi‑Fi gelince 4,6 sn'de sohbet yeniden kuruldu ve kesintide yazılan 28 mesaj teslim edildi (✓✓)**, sonra canlı sohbet sürdü.
- **Kapak kapatma (uyku) denemesi:** Kali tarafı doğru davrandı (3 sn'de sessizlik, relay denemesi, 30 sn'de kapanış); Mac tarafı ölçülemedi: Claude Code'un arka plan ortamı uykudan sonra yeniden başlayıp başlattığım işlemi ve geçici klasörü sildi. Uyanma yolu `wake_reconnects_chat` testiyle doğrulanıyor; gerçek uyku denemesi masaüstü uygulamasıyla (4.7) yapılacak.
- Testler: `netwatch` algılayıcı, `network_change_speeds_up_emergency` (çekirdek), `wake_reconnects_chat`, `network_change_keeps_healthy_session`, `remote_close_does_not_reconnect`, `reconnect_waits_for_peer_to_return`. Mac ve Linux 263 test.

Faz 3'te ağ değişimi yalnızca **sessizlikten** (≥ 3 sn) anlaşılıyor; dizüstünde kapak kapanıp
açılınca oturum boşta kalma süresiyle ölüyor.

- Algılama: macOS `SCNetworkReachability`/`NWPathMonitor` (Network.framework), Linux netlink
  (`RTM_NEWADDR/DELADDR`); uyanma: macOS `NSWorkspaceDidWakeNotification`, Linux logind
  `PrepareForSleep`. Tauri tarafında ya da küçük bir `hop-app::platform` modülünde.
- Ağ değişince: sinyal bağlantısı hemen sınanır (`SignalClient::check`), oturumlara "yol şüpheli"
  bildirilir → sessizliği beklemeden WAN acil durumu seviye 1 (yeni adaylar).
- Oturum öldüyse (boşta kalma, uyku): karşı çevrimiçiyse **yeni el sıkışma** (yeni IK), kuyruk
  kendiliğinden teslim. Kullanıcı yalnızca "yeniden bağlanıldı" görür.

### 4.3 Tauri kabuğu (yapıldı, 2026-11-25, #33)

- `desktop/` (ayrı workspace; Linux'ta WebKitGTK gerektirdiği için çekirdek testleri bundan bağımsız). Tauri 2, gömülü statik arayüz (`ui/`), **HTTP sunucusu yok**; sıkı CSP (`default-src 'self'`, satır içi betik yok, `freezePrototype`); yetenekler yalnızca `core:event:default` (dosya sistemi, kabuk, HTTP eklentisi yok).
- Açılışta `Node` başlar (`HOP_HOME` ya da `~/.hop`, CLI ile aynı klasör): gelen bağlantılar, kuyruk teslimi, ağ/uyku izleme.
- IPC komutları: `status`, `contacts`, `history`, `send`, `connect`, `path_status`; olaylar `hop://event` (`UiEvent`, `type` etiketli JSON: `message`, `delivered`, `step`, `started`, `relay`, `presence`, `closed`, `reconnecting`…). Sözleşme `ipc.rs` testlerinde sabit.
- Tek örnek (ikinci açılış pencereyi öne getirir), tepsi menüsü (Göster / Çık), pencere kapanınca tepside çevrimiçi kalma (K11), pencere odakta değilken gelen mesaja sistem bildirimi.
- Geçici deneme arayüzü (`ui/`, derleme adımı yok): kişiler, sohbet (⏳ ✓ ✓✓), canlı bağlantı paneli (yol türü, adım, taşıma, yerel/karşı port), olay günlüğü; kullanıcı içeriği yalnızca `textContent`. Asıl arayüz 4.5'te (Svelte, K7; Mac'e Node.js kurulumu gerekecek).
- Gerçek deneme (Mac'te uygulama, ayrı test hesabıyla ↔ Kali CLI, VDS sunucusu): Kali'nin mesajları pencerede aktı, kullanıcının pencereden yazdığı mesajlar Kali'ye ulaştı ve ✓✓ makbuzları geldi (IPv6 doğrudan).
- Linux: CI'da `desktop` işi (WebKitGTK paketleriyle derleme, clippy, test). Kali'de çalıştırmak için `sudo apt install libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev libxdo-dev` gerekir.
- Kurulum ekranı (kimlik oluşturma, davet ile kayıt) 4.5'e kaldı; şimdilik kimlik ve sunucu CLI ile ayarlanır.

### 4.5 Arayüz (yapıldı, 2026-11-25, #54)

- `desktop/ui-src/`: Svelte 5 + TypeScript + Vite (K7); çıktı `desktop/ui/` (git'te yok; `npm ci && npm run build`, CI'da da). `withGlobalTauri` kapalı, `@tauri-apps/api` ile tipli IPC (`src/lib/api.ts`, Rust tarafıyla aynı biçimler).
- Ekranlar: **kurulum** (kimlik → varsayılan sunucu (K10) ya da başka → kullanıcı adı + davet ile hesap); **kişiler** (çevrimiçi, doğrulanmamış işareti, P2P/relay rozeti, okunmamış sayısı, bekleyen istek rozeti); **sohbet** (⏳ ✓ ✓✓, çevrimdışına kuyruk); **bağlantı paneli** (doğrudan/relay/yeniden bağlanılıyor, adım, taşıma, yerel → karşı port, son 12 port değişimi şeridi); **arkadaş ekle** (kullanıcı adıyla arama + güvenlik numarası + istek, gelen/giden istekler, QR göster, QR ile ekle); **kişi ayrıntısı** (güvenlik numarası 5'li gruplar, doğrulama); **ayarlar** (taşıma, port değiştirme aralığı, bildirim ve içerik önizleme, cihaz bilgisi).
- v1 görsel kimliği (koyu yüzeyler, mavi vurgu, eş genişlikli etiketler); uzak yazı tipi yok (CSP). Kullanıcı içeriği yalnızca metin olarak (Svelte kaçışlı).
- Arka uç: `hop_app::account` (arama, istek, bekleyenler, kabul/ret, ayrıntı, doğrulama; CLI ile aynı TOFU kuralları), masaüstünde `setup.rs` komutları, `desktop.json` ayarları (taşıma ve aralık yeni oturumlarda).
- Testler: durum mantığı (vitest, 6), `svelte-check` 0 hata/uyarı, `account` uçtan uca testi; CI `desktop` işi arayüzü de derler ve sınar.
- Gerçek deneme: kullanıcı kurulumu arayüzden yaptı (varsayılan sunucu, davetle hesap), Kali'nin `hop qr` bağlantısını “QR ile ekle”ye yapıştırarak eşleşti, mesajı kuyruktan teslim edildi, Kali'nin cevapları ve canlı mesajlar geldi. Geri bildirim: taşıma ayarındaki "yalnızca doğrudan yolda" ifadesi anlaşılmadı → açıklama metni ve "TCP tercih et" adı.

### 4.7 Testler ve gerçek deneme (yapıldı, 2026-11-28, #53)

- **Otomatik:** masaüstü uçtan uca testi Linux CI'da (`desktop/e2e`, tauri-driver + WebKitWebDriver + gerçek `hop-server` + CLI arkadaş): kurulum → hesap → arkadaş ekleme → iki yönlü mesaj. İlk çalışmada gerçek bir hata buldu (hesap açınca kurulum ekranının sunucu yoklaması aynı kimlikle ikinci bağlantı açıp başlayan düğümü düşürüyordu → ekran "Başla"da kalıyordu); düzeltildi. Uygulama ↔ CLI uyumu bu testle sınanıyor.
- **Bulunan ve düzeltilen gerçek hatalar (4.6'dan sonra, gerçek kullanımda):** yeni arkadaş yeniden başlatana kadar çevrimdışı görünüyordu; aralık açık oturumda değişmiyordu; kişi listesinde olup sunucuda arkadaş olmayana "İstek gönder" gizleniyordu; bayat oturum yeniden bağlanmayı "meşgul" diye reddediyordu (uyku/uyanma testinin ara sıra düşmesinin kökü).
- **Gerçek deneme (kurulu v0.1.21, Mac @mac ↔ Kali @zoro, aynı ev):** arkadaşlık isteği ve kabul (önceden yalnız yerel eşleştirmeyle kişi listesindeki kişi), iki yönlü mesaj, yanıt, dosya (Kali İndirilenler'e; aynı ad varken `ad (1)`), **gerçek mikrofonla sesli mesaj** (macOS izni), **kapak kapat-aç**: Mac uyurken Kali'den yazılan mesajlar uyanınca kendiliğinden geldi, oturum devam etti. Hepsi sorunsuz.
- Faz 4 tamamlandı.

### 4.6 Paketleme ve CI (yapıldı, 2026-11-25, #52)

- `tauri build`: macOS `.app` + `.dmg` (evrensel: Apple Silicon + Intel), Linux `.deb` + `.AppImage`. `beforeBuildCommand` arayüzü derler; simge `desktop/icons/source-1024.png`'den üretildi.
- İmza (K9): Apple Developer hesabı yok → ad-hoc imza (`signingIdentity "-"`, hardened runtime). `codesign --verify --deep --strict` geçer; Gatekeeper noter onayı olmadığı için ilk açılışta uyarır (sağ tık → Aç). Kurulum: [DESKTOP.md](DESKTOP.md).
- `.github/workflows/desktop-release.yml`: `v*` etiketi, elle tetikleme ya da `netns/**` dalında `macos-latest` ve `ubuntu-22.04` üzerinde derler, `SHA256SUMS` ile yükler (`hop-macos`, `hop-linux`).
- Doğrulama: CI derlemesi (çalıştırma 45698556424) başarılı; indirilen `.dmg` `lipo` ile x86_64 + arm64, imza doğrulandı; CI'nın AppImage'i Kali'de açıldı ve sunucuya bağlandı. Boyutlar: `.dmg` ≈ 5,6 MB, `.deb` ≈ 9 MB, AppImage ≈ 112 MB (WebKitGTK gömülü).

### 4.4 QR ile eşleştirme (ayrıntı, §4.2)

**Yapıldı (2026-11-25, #26):**
- QR eşleştirme **ek bir yoldur**: nickname ile arama/istek/kabul, güvenlik numarası ve LAN `hop pair` aynen duruyor.
- Bağlantı: `hop2://pair?k=<kimlik>&s=<sunucu>&p=sha256:<parmak izi>&t=<16 bayt kod>&n=<nickname>`; okuyan taraf kimliği QR'dan alır (sertifika doğrulanır, sunucuya güvenilmez) ve kişiyi `Source::Qr`, doğrulanmış kaydeder.
- **Kanıt:** `HMAC-SHA256(kod, "hop/v2 pair" ‖ okuyanın kimliği)` arkadaşlık isteğine eklenir. Kod sunucuya gitmez; kanıt okuyanın kimliğine bağlı olduğu için sunucu ya da isteği gören biri onu kendi kimliğiyle kullanamaz.
- **Sunucu değişikliği (VDS'ye kuruldu, onayla):** `FriendRequest` ve `FriendRequestIn`'e isteğe bağlı `proof` (≤ 64 bayt); yalnızca o an çevrimiçi olan karşıya iletilir, veritabanına yazılmaz; eski istemci/sunucu alanı yok sayar (eski sunucuda QR isteği normal istek olur).
- Daveti gösteren düğüm: kanıt geçerli ve süresi dolmamış bir koda uyarsa kodu harcar, isteği kendiliğinden kabul eder, kişiyi doğrulanmış kaydeder (`NodeEvent::Paired`); uymazsa normal istek (elle kabul). Kodlar tek kullanımlık, 10 dk, `pair_offers` (0600).
- CLI: `hop qr` (terminalde QR + bağlantı, eşleşmeyi bekler), `hop scan <bağlantı>`. Masaüstü: `pair_offer` (SVG QR, `data:` URL) ve `pair_join` komutları, geçici arayüzde "QR göster" / "QR ile ekle".
- Testler: bağlantı/kanıt/kod birim testleri; uçtan uca (iki yabancı → doğrulanmış arkadaş + sohbet; kodun ikinci kullanımı, değiştirilmiş kod ve başka sunucunun QR'ı kendiliğinden kabul edilmez); sunucu (kanıt iletimi, 64 bayt sınırı); CLI süreçleriyle `qr` + `scan`. Mac ve Linux 270 test, masaüstü Kali'de de derleniyor.
- Gerçek deneme (VDS, güncel sunucu): Mac `hop qr` ↔ Kali `hop scan`: iki taraf saniyeler içinde arkadaş ve doğrulanmış (✓), güvenlik numarası gerekmedi.
- Kalan: mobilde kamerayla okuma (Faz 5); masaüstünde ekran görüntüsünden QR okuma yok (bağlantı yapıştırılıyor).

- A "QR göster" der: `hop2://pair?id=<PeerId>&k=<id_sign_pub>&s=<sunucu:port>&p=<sunucu parmak izi>&t=<token>`.
  Token: 16 bayt rastgele, tek kullanımlık, 10 dk geçerli, A'nın deposunda.
- B QR'ı okur (masaüstünde: bağlantıyı yapıştırma ya da ekran görüntüsünden okuma; mobilde kamera,
  Faz 5). B:
  1. Sunucu farklıysa uyarır (QR'daki sunucuya katılma ayrı onay).
  2. A'nın kimliğini QR'daki anahtarla **doğrulanmış** olarak sabitler (güvenlik numarası
     karşılaştırması gerekmez: anahtar fiziksel olarak gösterildi).
  3. Sunucuya arkadaşlık isteği gönderir ve ardından sinyal üzerinden (E2E, Noise) token'ı iletir.
- A token'ı doğrularsa isteği **kendiliğinden kabul eder** ve B'yi doğrulanmış olarak işaretler
  (B'nin kimliği Noise el sıkışmasında kanıtlanır). Yanlış/eski token → istek normal istek gibi
  bekler (otomatik kabul yok).
- ~~Sunucu protokolünde değişiklik gerekmez (token sinyal blob'unda gider).~~ **Düzeltme:** sunucu arkadaş olmayanlar arasında sinyal taşımadığı için kanıt arkadaşlık isteğine eklendi (aşağıda).
- Saldırı yüzeyi: QR'ı gören biri token'ı kullanabilir → tek kullanımlık + kısa ömür + A'nın
  ekranında "X seni ekledi" bildirimi.

## 4. Güvenlik ve gizlilik

- Tehdit modeli değişmez (protocol-v2 §3). Yeni yüzey: yerel arayüz ve IPC.
- IPC komutları yalnızca uygulamanın kendi penceresinden; Tauri yetenekleriyle sınırlanır.
- Arayüzde kullanıcı içeriği (mesaj, nickname) her zaman düz metin; Markdown/HTML yok.
- Bildirimlerde mesaj içeriği gösterimi ayarla kapatılabilir (kilit ekranında görünmesin).
- Loglar varsayılan olarak bilgi düzeyinde; mesaj içeriği ve anahtarlar asla loglanmaz (şu an da
  öyle; testle korunur).
- Güncelleme mekanizması (Tauri updater) **şimdilik yok**: imzalı güncelleme altyapısı ve sunucu
  gerektirir (K9 ile birlikte).

## 5. Test stratejisi

1. **Birim/entegrasyon (`hop-app`):** iki ya da üç `Node`, bellekte veritabanlı gerçek `hop-server`,
   localhost: çok oturum, kuyruk/makbuz, QR eşleştirme (doğru/yanlış/eski token), anahtar değişimi,
   eşzamanlı bağlanma, uyku benzetimi (sürücüyü dondurup yeniden başlatma).
2. **IPC sözleşmesi:** Tauri komutlarının JSON biçimi için anlık görüntü testleri (arayüz ↔ çekirdek
   sözleşmesi bozulmasın).
3. **Arayüz:** bileşen testleri (K7'ye göre); Linux CI'da `tauri-driver` (WebDriver) ile birkaç
   uçtan uca senaryo (hesap aç → arkadaş ekle → mesaj).
4. **NAT matrisi (#31) korunur:** CLI artık `hop-app` üzerinden çalıştığı için matris çekirdeği de
   sınar.
5. **Gerçek deneme:** Mac uygulaması ↔ Kali uygulaması (ev), Mac uygulaması (hotspot) ↔ Kali, uyku/
   uyanma (kapak kapat-aç), uygulama ↔ CLI karşılıklı uyumluluk.

## 6. Açık kararlar (yeni)

| # | Karar | Öneri | Neden |
|---|---|---|---|
| **K7** | Arayüz teknolojisi | **Svelte + TypeScript** (Vite), ek arayüz kütüphanesi yok | Canlı güncellenen listeler (mesaj, port paneli) için düz JS'ten düzenli; React'ten küçük ve hızlı; derlenince gömülü statik dosya |
| **K8** | Windows desteği | **Faz 4'te yok**, Faz 4 sonunda değerlendirilir | Test makinesi yok; Tauri ile derlemek kolay ama denenmeden yayınlanmamalı |
| **K9** | Kod imzalama / notarization | Şimdilik **imzasız** (macOS'ta "sağ tık → Aç") | Apple Developer hesabı yıllık ücretli; kişisel kullanım ve sunum için gerekmez |
| **K10** | Varsayılan sunucu | VDS adresi ve parmak izi uygulamaya gömülü, ayarlardan değiştirilebilir | İlk açılışı tek adıma indirir; K5 (alan adı) netleşince güncellenir |
| **K11** | Kapanınca davranış | Pencere kapanınca **tepside çevrimiçi kalır** (mesaj alır); "Çık" tamamen kapatır | Mesajlaşma uygulaması beklentisi; ayardan değiştirilebilir |

## 7. Riskler

| Risk | Etki | Önlem |
|---|---|---|
| `hop-app`'e taşıma CLI'yi bozar | Gerileme | Önce taşı, davranışı değiştirme; tüm CLI testleri + NAT matrisi geçmeden ilerleme |
| Çok oturum relay kotasını zorlar (kişi başına 3 allocation) | coturn 486 | Boşta oturum kapatma; 486'da yeni kimlik zaten var (3.10); gerekirse `user-quota` artışı (VDS, onayla) |
| Tauri 2 + Linux WebKitGTK farklılıkları | Görünüm/davranış farkı | Kali'de erken deneme (4.3 sonunda) |
| macOS imzasız uygulama uyarısı | Kullanıcı deneyimi | Belgede açıklama; K9 |
| Uyku/uyanma algılama platforma özel | Bakım yükü | İnce `platform` modülü; algılanamazsa Faz 3 davranışı (sessizlik) devam eder |

## 8. Faz 3'ten devreden açıklar (Faz 4'te ele alınanlar)

- Otomatik yeniden el sıkışma ve ağ değişiminin işletim sisteminden algılanması → **4.2**.
- Hesap silme komutu ve sunucudaki test hesaplarının temizliği → 4.1'de `hop-app`'e "hesabı sil"
  (sunucuya yeni istek; **sunucu değişikliği**, onaya sunulacak).
- Relay'den doğrudan yola geri dönüş → Faz 4 dışında kalır; boşta oturum kapatma sayesinde yeni
  oturum zaten önce doğrudan yolu dener.
