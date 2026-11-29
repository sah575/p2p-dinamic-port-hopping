# Faz 6 — Android (plan)

Durum: **tamamlandı** (6.1–6.7), 2026-11-29. İlk sürüm: `android-v0.1.0` (hop4z). Kullanıcı kararları: **yerli Kotlin + Jetpack Compose arayüz, Rust
çekirdeği UniFFI ile**; testler gerçek telefonda (USB, adb) + emülatörde; Mac'e yalnızca komut satırı
Android araçları (Android Studio yok). iOS (#35) bu fazda yok.

## 1. Amaç

Masaüstündeki hop'un Android'de çalışan hâli: aynı hesap/kimlik modeli, aynı P2P çekirdek (port
hopping, NAT geçişi, relay), aynı mesajlaşma özellikleri (süreli mesaj, yanıt, arşiv, dosya, sesli
mesaj). Telefona özgü iki iş: **arka planda yaşamak** (uyku/Doze, ağ değişimi, pil) ve
**uygulama kapalıyken uyandırılmak** (FCM).

## 2. Kararlar

| # | Karar | Gerekçe |
|---|---|---|
| K20 | Arayüz **Kotlin + Jetpack Compose**; çekirdek (`hop-app` düğümü dahil) değişmeden Rust'ta kalır, yeni `hop-ffi` crate'i **UniFFI** ile Kotlin bağlamaları üretir. Olaylar (NodeEvent) Kotlin'e geri çağırma (callback) arayüzüyle akar. | Kullanıcı kararı; protokol/kripto tek yerde kalır, Android tarafı yalnızca arayüz + platform |
| K21 | Hedefler: `aarch64-linux-android` (telefon ve Apple Silicon emülatörü) + `x86_64-linux-android` (CI'daki emülatör). `minSdk 26` (Android 8), `targetSdk 35`. Derleme `cargo-ndk` ile. | Güncel cihazların neredeyse tamamı; 32-bit ARM yok |
| K22 | Kimlik anahtarı uygulamanın özel klasöründe, **Android Keystore'daki dışa verilemeyen AES anahtarıyla şifreli** durur (`hop-app` KeyStore'una üçüncü arka uç: `android`, Kotlin geri çağırmasıyla). | Masaüstündeki "anahtar zinciri" karşılığı; root'suz cihazda anahtar çıkarılamaz |
| K23 | **(Güncellendi 2026-11-29: FCM varsa "arka planda çevrimiçi kal" varsayılan kapalı, yoksa açık; bkz. §3.7.)** Arka plan: sohbet açıkken / aktarım sürerken / kuyrukta teslim bekleyen mesaj varken **ön plan servisi** (kalıcı bildirim, tür `remoteMessaging`); boşta servis durur, uyandırma FCM ile. Pil optimizasyonu muafiyeti kullanıcıdan istenebilir ama zorunlu değil. | Sürekli açık bağlantı pili bitirir; Android 14+ ön plan servisi türü ister |
| K24 | **FCM uyandırma içeriksizdir:** sunucu yalnızca "uyan" der (gönderen bile yazılmaz); uygulama uyanır, sunucuya bağlanır, mesaj P2P gelir. Gönderen düğüm, karşı çevrimdışıysa sunucudan `wake` ister; sunucu yalnızca **arkadaşlar arası** ve hız sınırıyla iletir. Push jetonu sunucuda hesaba bağlı tutulur (hesap silinince silinir). | "Sunucu mesaj tutmaz" ilkesi; Google'a içerik gitmez |
| K25 | FCM için **kullanıcının kendi Firebase projesi** (ücretsiz). Sunucu FCM HTTP v1'e hizmet hesabı anahtarıyla gönderir; bu anahtar yalnızca VDS'te (`/var/lib/hop`, 600), TURN secret gibi sunucudan çıkmaz. | Google hesabı ve proje kullanıcıya ait; sır yönetimi Faz 2/sunucu güvenliğiyle aynı |
| K26 | Dağıtım: imzalı **APK, GitHub Releases** üzerinden (Play Store yok). İmza anahtarı yalnızca Mac'te + GitHub Actions secret'ında; yedeği kullanıcıda. | Mezuniyet projesi; Play hesabı ve inceleme gerekmez |
| K28 | Arayüz ↔ çekirdek sözleşmesi **masaüstüyle aynı**: komutlar ve olaylar yeni `hop-service` crate'inde (masaüstündeki Tauri'ye bağlı olmayan kod oraya taşındı); `hop-ffi` bunu `call(komut, JSON) → JSON` + olay geri çağırmasıyla açar. Kotlin'e her DTO için ayrı tip üretmek yerine JSON. | Mantık bir kez yazılır; iki arayüz aynı biçimlere dayanır (anlık görüntü testleri) |
| K27 | Sesli mesaj masaüstüyle aynı biçim (16 kHz tek kanal WAV, `FileKind::Voice`); Android'de `AudioRecord` ile PCM → WAV. Dosyalar Storage Access Framework (seçici / "Kaydet") ile; geniş depolama izni istenmez. | Masaüstüyle birlikte çalışır; izin yüzeyi küçük |

## 3. Görevler

| # | Görev | Bağımlı | Tahmin |
|---|---|---|---|
| 6.1 | **Araçlar + `hop-ffi`:** JDK 17, Android SDK/NDK, `cargo-ndk`, Rust hedefleri; `hop-ffi` (UniFFI) ile düğüm API'si (başlat, gönder, olay akışı, kişiler, hesap); `hop-app`'in Android'de derlenmesi (keyring yok → K22 arka ucu); Kotlin'den çağıran küçük test; CI'da Android derlemesi | — | 2,5 gün |
| 6.2 | **Uygulama iskeleti:** `android/` Gradle projesi, Compose; ilk açılış (kayıt, davet kodu, takma ad), kişiler + istekler, sohbet listesi, ayarlar; kimlik K22 ile | 6.1 | 2,5 gün |
| 6.3 | **Sohbet ekranı:** mesajlar, ✓/✓✓, ⏱ kalan süre, yanıt (basılı tut), arşiv, bağlantı durumu (doğrudan/relay, ↻) | 6.2 | 2 gün |
| 6.4 | **Arka plan:** ön plan servisi (K23), ağ değişimi (`ConnectivityManager` → düğümün ağ değişimi yolu), Doze/uyku sonrası yeniden bağlanma, pil optimizasyonu yönlendirmesi, bildirimler (yeni mesaj) | 6.2 | 2,5 gün |
| 6.5 | **Dosya + sesli mesaj:** SAF seçici, ilerleme, kabul/ret/iptal, kaydetme; mikrofon izni, basılı tut kayıt, oynatıcı | 6.3 | 2 gün |
| 6.6 | **FCM uyandırma (#38):** Firebase projesi (kullanıcı), sunucuda push jetonu + `wake` mesajı + hız sınırı + FCM HTTP v1; düğümde çevrimdışı arkadaşa `wake`; uygulamada FirebaseMessagingService → servis başlat; VDS'e dağıtım | 6.4 | 3 gün |
| 6.7 | Testler (Rust + Kotlin birim, emülatörde enstrümantasyon, CI), **uzun oturum port değiştirme testi** ve 6.5'in telefon denemesi (gerçek mikrofon, büyük dosya, mobil veri) (önce emülatörde, sonra telefonda gerçek ağda: 2–3 dk, ~15 adım, iki yönlü mesaj, kayıp kontrolü), gerçek deneme (telefon ↔ Mac ↔ Kali: hücresel ağ, Wi-Fi↔4G geçişi, ekran kapalı, uygulama kapalıyken FCM), imzalı APK sürümü, belgeler | hepsi | 2,5 gün |

Toplam ≈ 17 iş günü. Sıra: 6.1 → 6.2 → (6.3, 6.4 paralel olabilir) → 6.5 → 6.6 → 6.7.

## 3.1 6.1 Araçlar + `hop-ffi` (yapıldı, 2026-11-28, #67)

- Mac'e kuruldu: JDK 17, Android komut satırı araçları (SDK 35, build-tools 35, NDK r30, emülatör
  + `hop35` AVD), Gradle, Rust Android hedefleri, `cargo-ndk`. Ayrıntı: [ANDROID.md](ANDROID.md).
- **`hop-service`** (yeni): masaüstünün komut/olay katmanı Tauri'den ayrıldı (K28); masaüstü artık
  ince sarmalayıcı (`desktop/src/commands.rs`). Bildirim kararı (ayar, önizleme) de ortak.
  Uçtan uca test: kurulum → hesap → arkadaşlık → mesaj → bildirim.
- **Android anahtar deposu (K22):** `hop-app`'te platform arka ucu (`set_platform_backend`);
  Android'de `keyring` yerine Kotlin'in deposu. `hop-app` Android için derleniyor.
- **`hop-ffi`** (UniFFI 0.33): `HopCore` (kendi tokio'su, `suspend fun call`), `EventListener`,
  `SecretStore`, `setSecretStore`; Kotlin bağlamaları ve `.so` her derlemede üretilir.
- **`android/`** Gradle projesi (AGP 9.5, Kotlin 2.4, Gradle 9.9): `hopcore` kütüphane modülü.
  Kotlin JVM testi gerçek yerel sunucuyla iki hesabı uçtan uca mesajlaştırıyor; cihaz testi
  emülatörde (Android 15, arm64) geçti. CI'a `android` işi eklendi.
- Gerçek telefon denemesi 6.2'de (uygulama iskeletiyle birlikte).

## 3.2 6.2 Uygulama iskeleti (yapıldı, 2026-11-28, #68)

- `android/app` (Compose, Material 3; `applicationId` `hop.p2p`, `minSdk 26`, `targetSdk 35`,
  `compileSdk 37`): ilk açılış (kimlik → sunucu → hesap; masaüstüyle aynı adımlar), alt sekmeler
  **Sohbetler** (kişiler, çevrimiçi noktası), **Arkadaş ekle** (kullanıcı adıyla bul, güvenlik
  numarası, istek gönder, gelen/giden istekler), **Ayarlar** (taşıma, port aralığı, mesaj ömrü,
  bildirim ayarları, hakkında). Sohbet ekranı 6.3'te.
- **Kimlik deposu (K22):** `KeystoreSecrets` — AES-256-GCM, anahtar Android Keystore'da dışa
  verilemez; dosya adı hesap adının SHA-256'sı, hesap adı ek doğrulanmış veri. Yedekleme kapalı
  (`allowBackup=false`, veri aktarım kuralları): kimlik buluta/başka cihaza gitmez.
- `Hop` (çekirdek bağlantısı, uygulama ömrü) + `AppVm` (durum, olaylarla tazeleme); JSON
  `kotlinx.serialization` ile tiplere çözülür.
- Testler: model birim testleri (CI); cihaz testleri — Keystore deposu (yaz/oku/sil, dosyada düz
  metin yok, başka hesabın dosyası yerine konamaz) ve **arayüz akışı**: gerçek sinyal sunucusuna
  karşı kurulum → hesap → kullanıcı adıyla bulma → istek → karşı kabul eder → kişi çevrimiçi.
- **Gerçek cihaz (2026-11-28):** Samsung Galaxy A71, Android 13 — çekirdek + Keystore + arayüz
  akışı testleri geçti (Mac'teki yerel test sunucusuna `adb reverse` ile; gerçek sunucuya ve
  kullanıcının hesabına dokunulmadı). Emülatörde (Android 15) de geçti.
- Ertelenen: hesap silme ve kişi ayrıntısı ekranı (6.3), bildirimler (6.4), gerçek sunucuda
  telefon hesabı (davet kodu gerekir; 6.3'te Mac ↔ telefon mesajlaşmasıyla birlikte).

## 3.3 6.3 Sohbet ekranı (yapıldı, 2026-11-28, #69)

- `ChatModel.kt`: masaüstündeki `state.ts`'in Kotlin karşılığı — olaylardan sohbet durumu (gelen
  mesaj / okunmamış, ✓✓, süresi dolanların silinmesi, yol: doğrudan/relay, adım, port, sessiz,
  acil durum, ↻ yeniden bağlanma), kalan süre, alıntı kısaltma, güvenlik numarası; birim testli.
- Sohbet ekranı: balonlar, ✓/✓✓/⏳, ⏱ kalan süre (5 sn'de bir), basılı tut → Yanıtla / Kopyala /
  Arşivle ★, alıntı balonda ve yazma alanının üstünde, üst çubukta yol durumu ve "Bağlan".
  Gönderilen mesajın durumu oturum olaylarında geçmişten tazelenir (masaüstündeki gibi).
- Kişi bilgisi (güvenlik numarası, doğrulama anahtarı, kaynak), arşiv ekranı (arşivden çıkar),
  Ayarlar → Hesabı sil (kullanıcı adı yazılarak). Tek bildirim alanı en üst seviyede.
- Bulunan ve düzeltilen hatalar (emülatör testinde): sohbetten dönünce sekme sıfırlanıyordu;
  sohbetteki bildirim başka ekranda yeniden çıkıp düğmeyi kapatıyordu; geri tuşu açık klavyeyi
  kapatıp ekrandan çıkmıyordu (klavye gezinmede gizleniyor). Android'de anahtar deposu adı
  "Android Keystore".
- Testler: emülatörde uçtan uca (yerel sunucu): kurulum → arkadaş → mesaj ✓✓ → karşıdan alıntılı
  yanıt → basılı tut yanıt → arşiv → kişi bilgisi/doğrulama → arşiv ekranı → hesabı sil.
- **Gerçek ağ (2026-11-28):** Galaxy A71 **mobil veride (LTE, Wi‑Fi kapalı)**, gerçek sunucuda
  tek kullanımlık davetle geçici @t_tel6; Mac'te CLI @t_mac5 (ev ağı). İstek → kabul → telefondan
  mesaj ✓✓ (Mac'te "yol: doğrudan") → Mac'ten cevap telefonda → test hesabı telefondan silindi
  (sunucuda kalmadığı doğrulandı). Hücresel NAT ile ev NAT'ı arasında **doğrudan** bağlantı kuruldu;
  akış ~17 sn. Betik: `target/realtest/android-real.sh` (Mac tarafı), test: `RealServerTest`.

## 3.4 6.4 Arka plan (yapıldı, 2026-11-29, #70)

- **Ön plan servisi** (`HopService`, Android 14+ türü `remoteMessaging`): Android arka plandaki
  süreçleri dondurur/öldürür; servis süreci canlı tutar, düğüm `Hop`'ta (uygulama ömrü) yaşar.
  `START_STICKY`: sistem öldürürse yeniden kurulur. **K23 güncellemesi:** FCM (6.6) gelene kadar
  "Arka planda çevrimiçi kal" varsayılan **açık** (Ayarlar'dan kapatılabilir); boştayken durup
  FCM ile uyanma 6.6'da.
- **Bildirimler:** uygulama arkadayken yeni mesaj/dosya bildirimi (kanal "Mesajlar", kilit
  ekranında içerik gizli; önizleme ayarı çekirdekte); dokununca o sohbet açılır, sohbet açılınca
  bildirimi kalkar. Android 13+ bildirim izni ana ekranda istenir. Çekirdekte `Sink::notify`
  artık kişiyi de taşır.
- **Pil kısıtlaması:** Ayarlar'da durum ve "Kaldır" (sistem penceresi). Doze'da gecikme FCM (6.6)
  ile çözülecek.
- **Ağ değişimi:** çekirdeğin yoklaması (2 sn) Android'de de çalışıyor; ayrıca
  `ConnectivityManager` gerekmedi.
- **Gerçek denemede bulunan hata (düzeltildi):** NAT türü yalnızca açılışta ölçülüyordu. Telefon
  Wi‑Fi'de (port koruyan ev NAT'ı → adım başı STUN gereksiz) başlayıp mobil veriye (operatör
  NAT'ı → gerekli) geçince bayat planla kurulan oturum ilk port değişiminden sonra susuyordu;
  mesajlar gelmiyordu. Artık ağ değişince NAT yeniden ölçülüyor, plan değiştiyse oturumlar yeni
  planla yeniden kuruluyor (`Node::refresh_plan`, `Internal::Plan`).
- Android'de çekirdeğin günlükleri logcat'e (`hop-core`; olay türleri `hop-ev`, içerik yazılmaz).
- **Testler:** emülatörde `BackgroundTest` (servis + kalıcı bildirim, arkadayken mesaj → bildirim,
  bildirimden sohbet, ayarla servis durur); cihaz testleri ortak `FlowBase`.
- **Gerçek cihaz (Galaxy A71, Android 13, 2026-11-28/29), gerçek sunucu, Mac CLI ile
  (`RealBackgroundTest` + `target/realtest/android-bg.sh`):**

  | Senaryo (uygulama arkada, ekran kapalı) | Sonuç |
  |---|---|
  | Normal | bildirim 2–4,6 sn |
  | Mobil → Wi‑Fi | 2,5 sn |
  | Wi‑Fi → mobil (düzeltmeden önce) | 90 sn'de gelmedi (2 denemede) |
  | Wi‑Fi → mobil (düzeltmeden sonra) | 2,5 sn |
  | Mobil → Wi‑Fi (Wi‑Fi'de başlayınca) | Mac'te ✓✓ (kullanıcı uygulamayı açmıştı, bildirim gereksizdi) |
  | Telefondan Mac'e | 0,5 sn (Mac çevrimdışıyken kuyruk, açılınca 12 sn'de teslim) |
  | Doze | **ölçülemedi:** bu Samsung'da `deviceidle force-idle deep` derin uykuya geçmiyor |

## 3.5 6.5 Dosya + sesli mesaj (yapıldı, 2026-11-29, #71)

- **Model:** `Xfer` + `Chat.files`; dosya olayları (`file_offered/sending/progress/done/failed`,
  `expired`) ve mesajlarla dosya kartlarını zamana göre birleştiren `timeline()` (masaüstündeki
  `timelineOf` ile aynı kural); birim testli.
- **Dosya:** 📎 → sistem dosya seçici (SAF, geniş depolama izni yok) → içerik önbelleğe asıl adıyla
  kopyalanıp gönderilir (`Media.copyToCache`; açılışta temizlenir). Kartta kabul/ret, ilerleme
  çubuğu, iptal; gelen dosya uygulamanın `gelen/` klasörüne iner, **Aç** (FileProvider ile geçici
  izin; yalnızca `gelen/` paylaşılır) ve **Kaydet…** (kullanıcının seçtiği yere).
- **Sesli mesaj (K27):** 🎤 → `AudioRecord` 16 kHz tek kanal → WAV (masaüstüyle aynı biçim, en çok
  5 dk); kayıt çubuğunda süre, Gönder / İptal (masaüstüyle aynı akış). Mikrofon izni ilk kayıtta
  istenir. Gelen sesli mesaj kendiliğinden alınır, ▶ ile çalınır (`voice_path` → MediaPlayer),
  süresi dolunca iki tarafta silinir.
- **Bulunan hata (düzeltildi):** çekirdek çağrısı arayüzün coroutine kapsamından yapılınca Rust'ın
  "hazır" geri çağırması coroutine'i tokio iş parçacığında satır içinde sürdürüyor, yeniden Rust'a
  girilince JNA süreci çökertiyordu. `Hop.call` artık her zaman `Dispatchers.IO`'da çağırıyor.
- **Testler:** birim (aktarım yaşam döngüsü, ses kendiliğinden alma ve silinme, başarısızlık,
  zaman çizelgesi, boyut metni); emülatörde `FileVoiceTest`: gelen 300 KB dosya kabul → içerik
  bayt bayt aynı; seçici kopyası; giden dosya arkadaşa ulaşır; gelen sesli mesaj çalınır;
  mikrofonla kaydedilen sesli mesaj arkadaşa gider. Cihaz testlerinin hepsi (5) emülatörde geçti.
- Gerçek telefon denemesi (gerçek mikrofon, büyük dosya, mobil veri, relay sınırı 50 MB) 6.7'deki
  toplu turda.

## 3.6 6.6 FCM ile uyandırma (yapıldı, 2026-11-29, #38)

- **Protokol:** `set_push_token {platform, token}` → `ok`; `wake {to}` → `woken {status}`
  (`sent`, `online`, `no_token`, `unavailable`, `rate_limited`). Eski sunucu bunları tanımaz;
  istemci sessizce geçer.
- **Sunucu:** jeton DB'de (`push_tokens`, v1'den beri hazırdı; hesap silinince silinir).
  `wake`: yalnızca arkadaşlar, alıcı çevrimdışıysa; sınırlar: aynı çifte 30 sn'de bir, gönderen
  başına saatte 60. FCM HTTP v1 (`push.rs`): hizmet hesabı anahtarıyla RS256 JWT (`ring`) →
  OAuth2 erişim belirteci (önbellekte) → **içeriksiz** `{"t":"wake"}`, `priority: HIGH`,
  ömür 60 sn; gönderen/mesaj/kimlik yazılmaz. FCM "UNREGISTERED" → jeton silinir.
  `--fcm-credentials`; `deploy/install.sh` `/var/lib/hop/fcm.json` varsa açar (600, hop).
- **Çekirdek:** çevrimdışı arkadaşa mesaj kuyruğa girince `wake` (kişi başına 30 sn'de bir);
  jeton `<home>/push_token`, düğüm her açılışta sunucuya bildirir (`Service::set_push_token`,
  FFI `set_push_token`). Masaüstü de (jetonu olmadığı halde) telefonları uyandırır.
- **Android:** Firebase Messaging (BOM 35.1.0), **google-services.json yok** (K25): değerler
  `android/local.properties`'te `hop.fcm.*` (depoya girmez) → BuildConfig → `FirebaseApp` koddan
  başlatılır; otomatik başlatma ve analitik kapalı. Ayar yoksa FCM'siz derlenir.
  `HopFcmService`: jeton → çekirdek; `wake` → ön plan servisi (`HopService.wake`; "arka planda
  çevrimiçi kal" kapalıysa 90 sn sonra durur).
- **Testler:** sunucu — sahte Google (JWT RS256 imzası doğrulanır): içeriksiz bildirim, yüksek
  öncelik, hız sınırı, arkadaş olmayan reddedilir, belirteç önbelleği, geçersiz jeton, jeton
  kuralları ve hesap silmede silinme; hizmet katmanı — çevrimdışı arkadaşa mesaj → doğru jetona
  bildirim, içerik/gönderen sızmaz, 30 sn'de tek. Test RSA anahtarı çalışmada üretilir (depoda
  anahtar yok).
- **Gerçek FCM (2026-11-29, emülatör + Mac'te yerel sunucu, kullanıcının Firebase projesi):**
  uygulama süreci öldürüldü (`am kill`, arka plan servisi kapalı) → Mac CLI mesaj yazdı →
  sunucu gerçek FCM'e gönderdi → uygulama **2 sn'de** uyandı, 0,5 sn sonra çevrimiçi. (Teslim
  bu ortamda olmadı: emülatörün sanal NAT'ı Mac'le doğrudan yola izin vermiyor, yerel sunucuda
  TURN yok — gerçek sunucuda TURN var.) Betik: `target/realtest/push-local.sh`.
- **VDS (2026-11-29, kullanıcı onayıyla):** yeni hop-server (Mac'te `cargo zigbuild`, glibc
  2.39; CI fatura nedeniyle kapalı), `fcm.json` (içeriği okunmadan, 600 hop), `install.sh`:
  yedek alındı, "FCM ile uyandırma açık", parmak izi aynı, başarısız servis yok.
- Açık soru: FCM çalıştığına göre "arka planda çevrimiçi kal" varsayılanı kapalı mı olsun (pil)?
  Gerçek telefonda Doze + FCM ölçümü 6.7'de.

## 3.7 6.7 Testler, gerçek deneme, imzalı APK (yapıldı, 2026-11-29, #72)

**Yapıldı (2026-11-29):**
- **Uzun oturum port değiştirme (emülatör, `LongSessionTest`):** uygulama arayüzden canlı sohbet
  kurar, iki taraf 10 sn'de bir yazar. Sonuç: 158 sn, **16 adım**, iki tarafta 16'şar farklı
  port, acil durum 0, kopma 0, mesajlar iki yönde **15/15**, hepsi ✓✓.
- **İmzalı APK:** sürüm anahtarı `~/hop-backups/android/hop-release.jks` (PKCS12, RSA 4096,
  ~27 yıl; yalnız sahibi okur), parolası macOS Anahtar Zinciri'nde (`hop-apk-signing`, rastgele;
  kimse yazmadı). Gradle yolu `local.properties`'ten, parolayı Anahtar Zinciri'nden okur; depoda
  ikisi de yok. `./gradlew :app:assembleRelease` → `app-release.apk` (~21 MB, yalnız arm64,
  v2 imzalı). İmza sertifikası SHA-256: `d764fbf4ed8690598161727d1136fbe8eaf5f702a62bd8c60f082b0261710285`.
  Emülatörde açıldı, FCM jetonu alındı. **Anahtarın yedeği kullanıcıda** (kaybolursa kurulu
  uygulamalar güncellenemez).

**Telefonla toplu gerçek deneme (2026-11-29, Galaxy A71, mobil veri/LTE, gerçek sunucu, geçici
@t_tel11 ↔ Mac CLI @t_mac5; `RealRoundTest` + `target/realtest/android-round.sh`):**

| Deneme | Sonuç |
|---|---|
| Canlı sohbet 2,5 dk (port her 10 sn) | mesajlar iki yönde **15/15**, hepsi ✓✓; ekran bir süre kapalıyken de sürdü (gelenler bildirim oldu) |
| Gerçek mikrofonla sesli mesaj | 3,7 sn, 16 kHz WAV Mac'e ulaştı, ses var (RMS 56; sessiz ≈ 0) |
| 20 MB dosya telefon → Mac | **9,1 sn (2,2 MB/sn)**, doğrudan UDP yolu, SHA-256 aynı |
| FCM: uygulama kapalı (`am kill`) + ekran kapalı, arka plan servisi kapalı | Mac yazdı → telefon **2 sn'de** uyandı → mesaj **8 sn'de** ✓✓ |

Notlar: telefon Mac'in USB'sinden şarj olmadığı için "USB'deyken uyanık kal" işlemedi; deneme
için ekran zaman aşımı geçici 30 dk yapıldı, sonra 1 dk'ya döndü. Test hesabı sunucudan silindi,
uygulama kaldırıldı, Wi‑Fi ve ayarlar eski hâlinde. Gerçek ağdaki adım sayısı Mac günlüğü üzerine
yazıldığı için kaydedilmedi (oturum 2,5 dk, 10 sn aralık; emülatörde 16 adım ölçülmüştü).
Doze bu Samsung'da adb ile zorlanamıyor; FCM yüksek öncelikli olduğu için Doze'da da teslim edilir.

**K23 kararı (2026-11-29, kullanıcı):** "Arka planda çevrimiçi kal" varsayılanı **kapalı** — FCM
kullanılabiliyorsa (ayarlı derleme + Google Play Hizmetleri). Değilse varsayılan açık (başka türlü
mesaj alınamaz). Kullanıcının seçimi her zaman geçerli; ayar metni duruma göre açıklar.

**Ad ve ikon (2026-11-29, kullanıcı kararı):** uygulamanın görünen adı **hop4z**; ikon "portlar
arasında sıçrayan nokta" (mor zemin, üç port çubuğu, camgöbeği nokta izi). Tek kaynak:
`assets/icon/hop4z-art.svg` (kenarsız) ve `hop4z-macos.svg` (macOS ızgarası). Masaüstü ikonları
`npx tauri icon assets/icon/hop4z-macos-1024.png`; Android uyarlanabilir ikon (ön katman, tek renk
temalı ikon, zemin rengi) ve bildirim ikonu vektör olarak. Değişmeyenler (bilerek): paket adı
`hop.p2p`, masaüstü kimliği `io.github.sah575.hop`, CLI `hop`, crate adları, Anahtar Zinciri
servisleri — değişirse kurulu uygulamalar güncellenemez, Firebase bağlantısı kopar.

**Sürüm:** GitHub Releases `android-v0.1.0` — `hop4z-0.1.0.apk` (imzalı, arm64, ~21 MB) +
`SHA256SUMS`. Masaüstünün yeni ad/ikonlu paketleri CI dönünce ("Masaüstü paketleri") çıkar.
Ertelenen (isteğe bağlı): Mac ↔ Kali ↔ telefon üçlü deneme.

**Eski not — kalan:** telefonla toplu gerçek deneme (uzun oturum gerçek ağda, gerçek mikrofon, büyük dosya,
mobil veri/relay, uygulama kapalı + ekran kapalıyken FCM, Doze), "arka planda çevrimiçi kal"
varsayılanı kararı, isteğe bağlı Mac ↔ Kali ↔ telefon üçlü deneme, sürüm yayınlama (GitHub
Releases), belgeler.

## 4. Kullanıcıdan gerekenler (sırası gelince sorulur)

- 6.1: Homebrew ile kurulum onayı (JDK 17, Android komut satırı araçları, NDK, emülatör imajı; ≈ 5–6 GB).
- 6.2 / 6.7: telefonda Geliştirici seçenekleri + USB hata ayıklama; ilk bağlanışta telefonda "izin ver".
- 6.6: Firebase projesi oluşturma (Google hesabıyla, ücretsiz) ve hizmet hesabı anahtarını doğrudan
  VDS'e koyma adımı; `google-services.json` (gizli değil ama depoya girmez).
- 6.7: APK imza anahtarı yedeği; mikrofon, ekran kapalı, ağ geçişi gibi elle yapılacak adımlar.

## 5. Riskler

- **Android'in arka plan kısıtları** üreticiye göre değişir (Xiaomi, Samsung vb. agresif); gerçek
  cihaz testi şart, gerekirse kullanıcıya pil ayarı yönlendirmesi.
- **Hücresel ağlarda CGNAT / simetrik NAT:** doğrudan yol çoğu zaman olmaz, relay devrede; relay
  port aralığı (41 port ≈ 6 eşzamanlı oturum) yetmeyebilir → gerekirse genişletme (açık teknik iş).
- **UniFFI + async:** düğüm tokio üzerinde; FFI sınırında kendi runtime'ı olan bir tutucu nesne ve
  geri çağırmalarla olay akışı; Kotlin coroutine'lerine köprü.
