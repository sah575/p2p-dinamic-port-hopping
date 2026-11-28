# Faz 5 — Mesajlaşma özellikleri (plan)

Durum: taslak, 2026-11-26. Kullanıcı kararı: bu faz **Android'den önce** yapılır (mesaj modeli ve
protokol değiştiği için; Android çekirdeği ortak kullanır ve özellikleri hazır alır). Eski "Faz 5 —
Mobil" artık **Faz 6**; sesli arama **Faz 7** (Android'den sonra).

## 1. Amaç

1. **Kalıcı olmayan mesajlar:** uygulama açıldığında sohbetler boş, hiç konuşulmamış gibi. Mesajlar
   kısa süre sonra iki tarafta da silinir; sunucu zaten hiçbir mesaj tutmaz.
2. **Arşiv:** kullanıcının seçtiği mesajlar saklanır (yalnızca kendi cihazında).
3. **Yanıt:** WhatsApp'taki gibi mesaja basılı tut / sağ tık → Yanıtla; alıntı balonda görünür.
4. **Dosya aktarımı:** doğrudan P2P (ya da relay üzerinden şifreli); dosya sunucuda hiç durmaz.
5. **Sesli mesaj:** kaydet → gönder → balonda çal.

## 2. Kararlar

| # | Karar | Gerekçe |
|---|---|---|
| K12 | Her mesaj, **karşıya ulaştıktan 5 dakika sonra** iki tarafta da silinir; uygulamadan **çıkınca** tüm sohbet geçmişi silinir. Süre gönderen tarafından mesaja yazılır, iki taraf aynı süreyi uygular. Ayarlarda süre seçilebilir (1–60 dk, varsayılan 5). | Kullanıcının istediği "konuşur, 5 dk sonra silinir; çıkınca silinir" |
| K13 | **Teslim edilmemiş** giden mesajlar (karşı çevrimdışı) teslim edilene kadar yalnızca gönderenin cihazında, **şifreli** durur; teslimden sonra K12 işler. | Yoksa çevrimdışı mesajlaşma çalışmaz |
| K14 | Gelen mesajlar diske yazılmaz (yalnızca bellekte); bugünkü düz `inbox/` dosyaları kalkar. | "Mesajları tutmayacağız" |
| K15 | **Arşiv yalnızca yerel**, şifreli dosya (`archive/`), anahtar işletim sisteminin anahtar zincirinde (kimlik anahtarıyla aynı yer). Sunucuya hiçbir şey gitmez. Arşivlenen mesaj karşı tarafta silinse de sende kalır; karşıya "arşivledi" bilgisi gitmez. | Sunucu mesaj tutmaz ilkesi |
| K16 | Yanıt, alıntılanan mesajın kimliğini ve **kısa bir parçasını** (≤ 200 karakter) şifreli taşır; asıl mesaj silinmiş olsa da neye cevap verildiği görünür. | Mesajlar 5 dk'da silindiği için |
| K17 | Dosyalar yalnızca **iki taraf da çevrimiçiyken** gider (çevrimdışı kuyruğa alınmaz); alıcı kabul eder, nereye kaydedileceğini seçer. Üst sınır: doğrudan yolda 2 GB, relay yolunda 50 MB (VDS bant genişliği). Bütünlük SHA-256 ile. | Sunucuda durmaz; VDS'i yormaz |
| K18 | Sesli mesaj = WAV ses dosyası (16 kHz tek kanal, en çok 5 dk ≈ 9,6 MB), dosya aktarımıyla gider, mesaj gibi süreli silinir. (İlk plan Opus'tu; iki webview'da kodek desteği farklı olduğu için WAV.) | Ayrı protokol gerekmez |
| K19 | Sesli arama Faz 7'ye (#65): güvenilir olmayan (beklemeyen) datagram kanalı, Opus, titreşim tamponu, port değişiminde kesintisizlik ayrı çalışma ister. | En zor parça; Android sonrası |

## 3. Görevler

| # | Görev | Bağımlı | Tahmin |
|---|---|---|---|
| 5.1 (#57) ✅ | **Mesaj biçimi v2:** `TEXT` başlığına bayraklar, süre (`ttl_s`), isteğe bağlı yanıt (`reply_to` kimlik + parça); eski biçim okunmaya devam eder | — | 1 gün |
| 5.2 (#58) ✅ | **Süreli mesajlar:** gelen kutusu bellekte; teslim + süre dolunca iki tarafta silme; çıkışta silme; teslim edilmemiş giden kutusu şifreli; 7 günlük saklama kalkar; arayüzde kalan süre göstergesi ve ayar | 5.1 | 2 gün |
| 5.3 (#59) ✅ | **Yanıt:** sağ tık / basılı tut → Yanıtla, yazma alanının üstünde alıntı çubuğu, balonda alıntı, alıntıya tıklayınca asıl mesaja kaydırma (hâlâ duruyorsa) | 5.1 | 1,5 gün |
| 5.4 (#60) ✅ | **Arşiv:** mesaj(lar)ı seç → Arşivle; şifreli yerel arşiv; arşiv ekranı (kişiye göre, arama, silme) | 5.2 | 1,5 gün |
| 5.5 (#61) ✅ | **Dosya aktarımı çekirdeği:** ayrı kanal; TEKLİF / KABUL / PARÇA / BİTTİ / İPTAL; akış denetimi ve sohbetin dosya arkasında beklememesi (öncelik); SHA-256; yol türüne göre sınır; kopma ve uykuda temiz iptal | 5.1 | 3 gün |
| 5.6 (#62) ✅ | **Dosya arayüzü:** sürükle-bırak / ataş düğmesi, ilerleme çubuğu, kabul/ret, kaydetme yeri, iptal | 5.5 | 1,5 gün |
| 5.7 (#63) ✅ | **Sesli mesaj:** mikrofon izni (macOS `NSMicrophoneUsageDescription`, Linux WebKitGTK), kayıt (basılı tut), Opus, balonda oynatıcı, süreli silme | 5.5, 5.2 | 2 gün |
| 5.8 (#64) ✅ | Testler (çekirdek + düğüm + arayüz), gerçek deneme (Mac ↔ Kali ↔ uzak arkadaş), belgeler | hepsi | 1,5 gün |

Toplam ≈ 14 iş günü. Sıra: 5.1 → 5.2 → (5.3, 5.5 paralel olabilir) → 5.4, 5.6 → 5.7 → 5.8.

## 3.1 5.1 Mesaj biçimi v2 (yapıldı, 2026-11-26, #57)

- `hop_core::app`: `TEXT2` (ömür `ttl_s` ≤ 7 gün, isteğe bağlı yanıt: kimlik + ≤ 200 karakterlik alıntı, karakter sınırında kısaltılır); eski `TEXT` okunur (süresiz). Bozuk girdiler reddedilir; yeni fuzz hedefi `app_msg` (60 sn, 20 milyon girdi, çökme yok).
- `hop-app`: `Draft` (metin + ömür + yanıt); giden kutusu satırı ömrü ve yanıtı saklar (kuyruktan yeniden gönderimde kaybolmaz; eski 5 alanlı satırlar okunur); `Node::send_reply`, `NodeOpts::msg_ttl_s` (varsayılan 300 sn); `SessionEvent::Message` ömür ve yanıtı taşır. CLI yanıtı `↪ “alıntı”` satırıyla gösterir; masaüstü olayı `ttl_s` + `reply` taşır (arayüz 5.3'te).
- Silme henüz yok (5.2). Testler: kodlama/çözme, giden kutusu, düğüm uçtan uca (canlı + çevrimdışı kuyruk). Gerçek deneme 5.2 ile birlikte (Kali o an erişilemedi).
- Uyumluluk: eski sürüm `TEXT2`'yi çözemez (uyarı verir, mesaj görünmez) — iki taraf da güncel olmalı.

## 3.2 5.2 Süreli mesajlar (yapıldı, 2026-11-26, #58)

- **Gelen mesajlar diske yazılmaz:** düğümün belleğinde (`Node::history`); yeniden gönderimde çift göstermemek için yalnızca kimlikler `seen/` altında (içerik yok, 7 gün). Eski düz metin `inbox/` ilk açılışta silinir.
- **Giden kutusu şifreli:** `hop_core::sealed` (XChaCha20-Poly1305, rastgele nonce, dosya yolu bağlam olarak), anahtar kimlikten HKDF ile (`Identity::storage_key`); eski düz metin giden kutusu ilk okumada şifrelenir. Yazmalar tek kilit altında (oturum görevleri + düğüm).
- **Silme:** alıcıda makbuzla, göndericide makbuz gelince ömür başlar; düğüm saniyede bir (duvar saatine göre, uykudan sonra da) süresi dolanı siler ve `NodeEvent::Expired` bildirir; gelen metin silinirken üzerine yazılır. Çıkışta (ve açılışta, çökme ihtimaline karşı) teslim edilmiş bütün mesajlar silinir; teslim edilmemişler kalır.
- **Masaüstü:** geçmiş düğümden; balonda ⏱ kalan süre (5 sn'de bir); süresi dolan kalkar; Ayarlar'da "mesajlar silinsin: teslimden N dk sonra" (1–60, varsayılan 5); boş sohbet metninde ekran görüntüsü uyarısı. Yanıtın alıntısı balonda görünür (yanıt yazma 5.3'te).
- **CLI:** `hop inbox` artık içerik göstermez (açıklama yazar); `hop send` kısa oturumda gelen mesajları ekrana basar (saklanmadıkları için).
- Testler: şifreleme/açma ve kurcalama, anahtar türetme, giden kutusu şifreli + taşıma + çıkışta silme, görülen kimlikler, düğümde iki tarafta silinme + çıkış + yeniden açılışta kuyruk, CLI uçtan uca; 284 test.
- Gerçek deneme (2026-11-26, Mac ↔ Kali, CLI, ayrı test hesapları t_mac5/t_kali5): canlı teslim ✓✓ ve gönderenin çıkışında silme; Kali kapalıyken kuyruk diskte şifreli (`HOPS1`, ne düz metin ne base64), Kali açılınca teslim; 5 dk sonra iki silinme Mac günlüğünde tam zamanında (gönderen tarafı 11:15:47, alıcı tarafı 11:15:51); Kali'de gelen içerik yok, yalnızca kimlikler. Bulunan hata: kişi listesinde olup sunucuda arkadaş olmayan biri için "İstek gönder" gizleniyordu → düzeltildi (`Found::friend`).

## 3.3 5.3 Mesaja yanıt (yapıldı, 2026-11-26, #59)

- Masaüstü: mesaja **sağ tık** ya da **basılı tut** (500 ms) → menü (↩ Yanıtla, ⧉ Kopyala); balonun yanında üzerine gelince ↩ düğmesi (klavyeyle de odaklanır). Yazma alanının üstünde alıntı çubuğu (kimin mesajı + alıntı, ✕ / Esc ile iptal); yanıtlanan mesajın süresi dolarsa çubuk kalkar.
- Balonda alıntı (sahibi: "Sen" ya da kişinin adı; asıl mesaj silinmişse yalnızca alıntı). Alıntıya tıklayınca asıl mesaja kaydırır ve kısa süre vurgular; silinmişse "süresi dolmuş" uyarısı.
- `send` komutu `reply: {id, text}` alır; alıntı çekirdekte 200 karaktere kısaltılır (arayüz önizlemesi aynı kuralla, emoji bölünmez).
- Testler: IPC (yanıt ayrıştırma/kısaltma, hatalı kimlik), arayüz durum mantığı (kısaltma, alıntı sahibi); arayüz sahte arka uçla tarayıcıda denendi (menü, çubuk, gönderim, alıntıya atlama, silinmiş alıntı uyarısı). Yanıtın karşıya ulaşması 5.1'in düğüm testinde.

## 3.4 5.4 Yerel şifreli arşiv (yapıldı, 2026-11-26, #60)

- `hop_app::archive`: tek dosya `~/.hop/archive`, `hop_core::sealed` ile şifreli, anahtar `Identity::storage_key("archive")` (giden kutusu anahtarından ayrı). Kişi + kimlik başına tekil; en çok 10 000 mesaj. Arşiv süreli silmeden ve çıkıştaki silmeden muaf; sunucuya ya da karşıya hiçbir şey gitmez.
- Masaüstü: mesaj menüsünde **★ Arşivle** ve **☐ Seç…** (onay kutularıyla birden çok mesaj, alttaki çubukta "N mesaj seçildi · ★ Arşivle · İptal"); arşivlenmiş mesajda ★. Kenar çubuğunda ★ **Arşiv** ekranı: arama (Türkçe büyük/küçük harf), kişiye göre süzme, alıntılar, tek tek silme.
- Komutlar: `archive_add` (mesaj düğümün geçmişinden alınır; süresi dolduysa hata), `archive_ids`, `archive_list`, `archive_remove`.
- Testler: arşiv birim testi (ekleme/tekil/şifreli/başka kimlikle ve giden kutusu anahtarıyla açılmaz/silme), IPC biçimi; arayüz sahte arka uçla tarayıcıda denendi (tek arşivleme + ★, seçimle iki mesaj, arşiv ekranı, "KIZILAY" → "Kızılay" araması, silme, doğru çağrılar).
- Not: tam test takımında bir kez `wake_reconnects_chat` zaman aşımı (yük altında); tek başına 4/4, dosya 3/3 geçti — tekrar ederse incelenecek.

## 3.5 5.5 P2P dosya aktarımı çekirdeği (yapıldı, 2026-11-26, #61)

- `hop_core::app`: `0xA2` dosya mesajları (TEKLİF / KABUL / PARÇA ≤ 64 KiB / BİTTİ / İPTAL / İLERLEME); bozuk girdiler reddedilir; fuzz `app_msg` dosya mesajlarını da kapsar (46 sn, 15,5 milyon girdi, çökme yok).
- `hop_app::files::Transfers`: ağdan bağımsız durum makinesi (gönderilecek baytlar + olaylar). Gönderen özet (SHA-256) arka planda çıkarılınca teklif eder; kabulden sonra 32 KiB parçalar, alıcının onayından en çok 256 KiB önde (sohbet mesajları dosyanın arkasında beklemez); son onay alıcı özeti doğruladıktan sonra gider (gönderen başarıyı ancak o zaman görür — test sırasında bulunan hata). Alıcı `.part` dosyasına yazar, ofset/boyut denetler, özet tutarsa asıl adına taşır (var olanın üzerine yazmaz). Ad temizlenir (yol, denetim karakteri, baştaki nokta), çakışmada `ad (1).uzantı`.
- Sınırlar (K17): doğrudan 2 GB, relay 50 MB; yol aktarım sırasında relay'e düşerse büyük aktarım iki tarafta iptal; aynı anda en çok 4 aktarım; yalnızca iki taraf çevrimiçiyken (`Node::send_file` çevrimdışıda hata). Oturum koparsa yarım `.part` silinir.
- `Node::send_file / accept_file / reject_file / cancel_file`, `NodeOpts::accept_files_dir`; `SessionEvent::File{Offered,Sending,Progress,Done,Failed}`. CLI: `hop sendfile AD YOL`, `hop online --accept-files KLASÖR` (yoksa teklifler reddedilir). Masaüstü arayüzü 5.6'da.
- Testler: durum makinesi (uçtan uca, pencere, bozuk özet, ret, iptal, relay sınırı, kopma, ad temizleme), düğüm uçtan uca (3 MB, aktarım sırasında sohbet mesajı önce gelir, ret, çevrimdışı); 290 test.
- Gerçek deneme (Mac → Kali, aynı ev, IPv6 doğrudan, test hesapları): 25 MB rastgele dosya ~20 sn'de (≈ 1,2 MB/sn), aktarım sırasında port değişti (adım 1), iki tarafta SHA-256 aynı. Hız LAN için düşük — pencere/ARQ ayarı 5.8'de ya da ayrı iş olarak bakılacak.

## 3.6 5.6 Dosya aktarımı arayüzü (yapıldı, 2026-11-26, #62)

- Sohbette 📎 düğmesi (dosya seçme penceresi **Rust tarafında** açılır: `tauri-plugin-dialog` yalnızca komuttan kullanılır, webview'a yeni izin verilmedi) ve pencereye **sürükle-bırak** ("Bırak: X adlı kişiye gönder" katmanı).
- Dosya kartları: gelen teklifte **Kabul et / Reddet**, aktarımda ilerleme çubuğu (boyut / toplam) ve **İptal**, bitince "İndirilenler'e kaydedildi" + **Klasörde göster** (yalnızca İndirilenler içindeki dosya; dışarı kaçan yol reddedilir), gönderende "karşıya ulaştı ve doğrulandı", hatada sebep; bitmiş kart ✕ ile kapanır. Gelen teklif bildirim + toast + okunmamış sayısı.
- Gelen dosyalar `~/Downloads`'a, çakışmada `ad (1).uzantı`.
- Testler: IPC biçimleri, aktarım kimliği/gösterme kuralları, arayüz durum mantığı (teklif → ilerleme → bitti, başarısız, kapatma); arayüz sahte arka uçla tarayıcıda denendi (teklif kartı, gönderim ilerlemesi, kabul çağrısı, bitiş, Klasörde göster). Ağ tarafı 5.5'in gerçek denemesinde.

## 3.7 5.7 Sesli mesaj (yapıldı, 2026-11-26, #63)

- Kayıt webview'da: mikrofon → 16 kHz, tek kanal, 16 bit **WAV** (iki webview'da da kodeksiz çalınır; Opus yerine — K18 güncellendi: WAV, 5 dk ≈ 9,6 MB, relay sınırının altında). 🎤 düğmesi → kayıt çubuğu (kırmızı nokta, süre / 5:00, Gönder, İptal); 5 dk'da kendiliğinden gönderir; 1 sn'den kısa kayıt gönderilmez.
- Gönderim dosya aktarımıyla (`FileKind::Voice`, mesaj ömrüyle). Alıcı düğüm sesli mesajı **sormadan** `~/.hop/voice` altına alır (en çok 12 MB); iki tarafta da balonda **▶ Dinle** (dosya Rust komutuyla okunur, `blob:` adresiyle çalınır; CSP'ye yalnızca `media-src blob:` eklendi). Ömür dolunca iki tarafta dosya silinir ve balon kalkar (`NodeEvent::Expired`); açılışta ve çıkışta `voice/` klasörü silinir.
- İzinler: webview yalnızca **mikrofon** isteyebilir (Tauri izin işleyicisi; kamera, konum, ekran paylaşımı reddedilir). macOS: `Info.plist` (`NSMicrophoneUsageDescription`) + `Entitlements.plist` (`com.apple.security.device.audio-input`, hardened runtime). Linux: WebKitGTK `enable-media-stream` açılır (`webkit2gtk` 2.0.2).
- Testler: WAV kodlama/seyreltme/base64 (vitest), arayüz durumu (sesli teklifte kabul sorulmaz, süresi dolunca kalkar), düğüm uçtan uca (otomatik alma, iki tarafta oynatılabilir dosya, ömür dolunca iki tarafta silme, büyük kayıt reddi, çıkışta temizlik); arayüz tarayıcıda **sahte mikrofonla** (osilatör) denendi: kayıt çubuğu, 7,5 sn'lik geçerli WAV, gelen sesli mesaj, oynatıcının dosyayı çözmesi, süresi dolunca kalkma. Linux derlemesi Kali'de (clippy temiz).
- **Denenmedi:** gerçek mikrofonla kayıt (macOS izin penceresi ve Linux mikrofonu kullanıcı gerektirir) — paket kurulunca denenecek.

## 3.8 5.8 Son testler ve hız (yapıldı, 2026-11-28, #64)

- **Dosya hızı:** yerelde 76 MB/sn idi, gerçek Wi-Fi'de (Mac ↔ Kali, RTT ort. 85 ms, dalgalı) 1,2 MB/sn. Sebep: güvenilir kanal kaybı yalnızca zaman aşımıyla (≥ 200 ms) fark ediyordu ve tek seferde 256 parçalık hızlandırılmamış patlamalar gidiyordu. Yapılan (4f1735c):
  - **Hızlı yeniden gönderim** (RFC 9002 paket eşiği = 3): sonraki parçalar onaylanınca aradaki kayıp hemen yeniden gönderilir → ölçüm 1,2 → ≈ 2 MB/sn.
  - **Tıkanıklık penceresi** (Reno benzeri): 32 parçadan başlar, onaylarla büyür (en çok 1024), kayıpta yarıya, zaman aşımında 4'e iner; zaman aşımında da en çok bir pencere kadar yeniden gönderilir. **Kontrol kanalı** (acil durum, adaylar) pencereden muaftır — yoksa ağ değişiminde kurtarma mesajları kayıp sohbet verisinin arkasında kalıyordu (netsim testi yakaladı).
  - Dosya penceresi 256 KB → 1 MB (85 ms RTT'de üst sınır ≈ 12 MB/sn). Yerelde 60 MB/sn. **Gerçek Wi-Fi ölçümü Kali erişilince** (2026-11-28'de erişilemedi).
- **Bulunan gerçek hata (düzeltildi):** bir taraf oturumu kaybedip (uyku, çökme; CLOSE yolda kaybolmuş) yeniden bağlanınca karşı taraf bayat oturumu yüzünden "meşgul" diyordu; bayat oturum zaman aşımına uğrayana kadar (20 sn'den uzun) bağlanılamıyordu. Ara sıra düşen `wake_reconnects_chat` testinin kökü buydu. Artık var olan oturum varken gelen yeni el sıkışma eskisinin yerini alır (oturum kuşağı ile eski oturumun olayları yenisini etkilemez). Test: `stale_session_is_replaced_by_new_handshake` (düzeltme olmadan düşer); yük altında 6/6.
- **Gerçek ölçüm (2026-11-28, Mac → Kali, aynı ev, IPv6 doğrudan, RTT ≈ 6 ms):** 25 MB üç kez 16–20 sn (≈ 1,2–1,6 MB/sn), üçünde de SHA-256 aynı. Aynı bağlantıda düz `scp` (TCP) 2,8 MB/sn — ağın kendisi yavaş (≈ 22 Mbit/sn); hop TCP'nin ≈ %55'inde. Pencere artık darboğaz değil (6 ms RTT'de 1 MB pencere yeter); kalan fark büyük olasılıkla küçük UDP paketleri (≈ 1,2 KB) ve Wi-Fi'nin UDP patlamalarına davranışı — paket boyu / hızlandırma (pacing) ileride.
- **Ara sıra düşen test:** `periodic_rekey_keeps_session_alive` ≈ 200'de 1 (bu değişiklikten önce de aynı) — #66.
- **Masaüstü uçtan uca testi** (Linux CI, `desktop/e2e`): hesap aç → arkadaş ekle → iki yönlü mesaj; ilk çalışmada gerçek bir hata buldu (hesap açınca ekran "Başla"da kalıyordu) — düzeltildi.
- Gerçek denemeler: süreli silme ve şifreli kuyruk (5.2), dosya aktarımı (5.5 + yukarıdaki ölçüm) test hesaplarıyla Mac ↔ Kali; yanıt, arşiv, dosya ve sesli mesaj arayüzü tarayıcıda sahte arka uç/mikrofonla. **Gerçek mikrofonla kayıt kullanıcıda denenecek.**

## 3.9 Faz 5 sonucu

Faz 5 tamamlandı (2026-11-28): mesaj biçimi v2 (ömür + yanıt), süreli ve sunucuda hiç tutulmayan mesajlar (gelenler yalnızca bellekte, giden kutusu şifreli), yerel şifreli arşiv, WhatsApp benzeri yanıt, P2P dosya aktarımı (2 GB / relay 50 MB, SHA-256 doğrulamalı), sesli mesaj (WAV, mikrofon izni yalnızca mikrofon). Yan kazanımlar: güvenilir kanalda hızlı yeniden gönderim + tıkanıklık denetimi, bayat oturum hatası, hesap silme, sunucu sıkılaştırma (#55), masaüstü uçtan uca CI testi. Sonradan kapananlar (2026-11-28): gerçek mikrofon denemesi (4.7 turunda), #66 (benzetimde port çakışması; gerçek sürücü zaten yedek porta geçiyordu), dosya hızı: kayıpta 0,7 küçülme + RTT başına +4 ile aynı Wi-Fi'de 4,0 → 6,1 MB/sn (TCP 12 MB/sn). Kalan fark: küçük UDP paketleri (1200 bayt) ve tek iş parçacıklı sürücü — ileride.

## 4. Protokol eklemeleri (`hop-core::app`)

```text
TEXT2    0xA1 ‖ 0x03 ‖ id[16] ‖ sent_at_ms u64 ‖ ttl_s u32 ‖ bayrak u8
                ‖ [reply_id[16] ‖ alıntı_uzunluğu u16 ‖ alıntı (UTF-8, ≤ 200 karakter)]  (bayrak bit0)
                ‖ metin (UTF-8)
RECEIPT  0xA1 ‖ 0x02 ‖ id[16]                      (değişmez; süre makbuzla başlar)
FILE_OFFER   0xA2 ‖ 0x01 ‖ fid[16] ‖ boyut u64 ‖ sha256[32] ‖ tür u8 (dosya/ses) ‖ ttl_s u32 ‖ ad
FILE_ACCEPT  0xA2 ‖ 0x02 ‖ fid[16] ‖ kabul u8
FILE_CHUNK   0xA2 ‖ 0x03 ‖ fid[16] ‖ ofset u64 ‖ veri (≤ 64 KiB)
FILE_DONE    0xA2 ‖ 0x04 ‖ fid[16]
FILE_CANCEL  0xA2 ‖ 0x05 ‖ fid[16] ‖ sebep u8
```

- Eski sürüm `TEXT2`'yi bilinmeyen tür sayar: iki taraf da güncel olmalı (sürüm satırından görülür).
- Dosya parçaları ayrı bir güvenilir kanalda (2) gider; gönderici kuyruktaki dosya baytlarını sınırlar,
  sohbet mesajları her zaman önce gönderilir (aynı ARQ'da öncelik).
- Süre, alıcıda **makbuzu gönderdiği an**, göndericide **makbuzu aldığı an** başlar; iki taraf
  birkaç saniye farkla siler (saatler eşit olmak zorunda değil).

## 5. Güvenlik ve gizlilik

- Silme gerçek silme: bellekteki metin üzerine yazılır (`zeroize`), diskte yalnızca şifreli giden
  kutusu ve şifreli arşiv var.
- Karşı tarafın ekran görüntüsü almasını ya da arşivlemesini engellemek mümkün değil; arayüz bunu
  söyler ("süreli mesaj karşı tarafın kaydetmesini engellemez").
- Dosya adı karşıdan gelir: yol karakterleri temizlenir, kaydetme yerini kullanıcı seçer; dosya
  otomatik açılmaz.
- Relay yolunda büyük dosya reddedilir (K17); VDS'te ayrıca coturn kotası (#55).

## 6. Test stratejisi

1. Çekirdek: `TEXT2` / dosya mesajları kodlama-çözme, bozuk girdiler (fuzz hedefi eklenir).
2. Düğüm: süre dolunca iki tarafta silinme (sahte saat), çevrimdışı kuyruk teslim sonrası silinme,
   yanıt parçası, dosya aktarımı (doğrudan + kopma + iptal + bütünlük hatası), sohbetin büyük dosya
   sırasında gecikmemesi.
3. Arayüz: durum mantığı (vitest), IPC sözleşmesi.
4. Gerçek: Mac ↔ Kali (aynı ev), uzak arkadaş (NAT↔NAT, gerekirse relay sınırı), uyku sırasında dosya.
