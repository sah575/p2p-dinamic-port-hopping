# Android (Faz 6)

Plan ve kararlar: [FAZ6-PLAN.md](FAZ6-PLAN.md). Bu belge yapıyı ve derlemeyi anlatır.

## Katmanlar

```text
Kotlin arayüz (android/app: Compose, AppVm, Hop)
   │  suspend fun call(komut, JSON) → JSON      EventListener.onEvent(UiEvent JSON)
   ▼
hop-ffi (UniFFI, libhop_ffi.so)   ── SecretStore (Kotlin: Android Keystore, K22)
   ▼
hop-service  ← masaüstü (Tauri) de aynı katmanı kullanır
   ▼
hop-app (düğüm, kişiler, mesajlar, dosyalar) → hop-net → hop-core
```

- **Sözleşme tek:** komut adları, argümanlar ve sonuçlar masaüstündeki Tauri komutlarıyla
  aynı (`crates/hop-service`, `desktop/src/commands.rs`). Olaylar `hop_service::ipc::UiEvent`
  JSON'u (`{"type": "message", ...}`); biçimler `ipc.rs` testlerinde sabit.
- **Çalışma zamanı:** `HopCore` kendi tokio çalışma zamanını taşır (2 iş parçacığı); Kotlin'den
  gelen her çağrı oraya gönderilir, Kotlin tarafında `suspend` fonksiyondur.
- **Kimlik anahtarı:** `setSecretStore(...)` uygulama açılışında bir kez çağrılır; `hop-app`
  "anahtar zinciri" olarak bunu kullanır (`identity` dosyasında `store=keyring`). Masaüstünde
  çağrılmazsa OS anahtar zinciri kullanılır.
- Android'e özgü komutlar: `send_file` (yol: seçicinin içeriği önbelleğe kopyalanır),
  `voice_path` (oynatıcı dosyayı okur), `send_voice` (`wav_b64`).

## Gerekenler (Mac)

- JDK 17 (`brew install openjdk@17`), Gradle (yalnızca wrapper üretmek için).
- Android komut satırı araçları: `~/Library/Android/sdk` altında `platform-tools`,
  `platforms;android-35`, `build-tools;35.0.0`, `ndk;30.0.16248370`, `emulator`,
  `system-images;android-35;google_apis;arm64-v8a`; emülatör: `hop35` (Pixel 7).
- Rust hedefleri `aarch64-linux-android`, `x86_64-linux-android` ve `cargo-ndk`.
- `android/local.properties`: `sdk.dir=/Users/<kullanıcı>/Library/Android/sdk` (depoya girmez).

## Derleme ve testler

```bash
cd android
JAVA_HOME=/opt/homebrew/opt/openjdk@17 ./gradlew :hopcore:testDebugUnitTest
```

`preBuild` → `scripts/build-rust.sh`: bilgisayar kütüphanesi (`target/debug`), Kotlin
bağlamaları (`hopcore/build/generated/uniffi`) ve Android `.so`'ları
(`hopcore/build/rustJniLibs`, varsayılan yalnızca `arm64-v8a`; `-Phop.abis=arm64-v8a,x86_64`).
Üretilen dosyalar depoya girmez.

- **JVM testi** (`hopcore/src/test`): bilgisayar kütüphanesini JNA ile yükler, yerel bir
  `hop-server` açar, iki hesabı Kotlin'den kurar, arkadaş yapar, mesajlaştırır; gizli anahtarlar
  Kotlin deposunda. CI'da `android` işi bunu çalıştırır.
- **Cihaz testi** (`hopcore/src/androidTest`): emülatör ya da USB'deki telefonda `.so`'nun
  yüklenmesi ve kimliğin platform deposuna yazılması.

```bash
~/Library/Android/sdk/emulator/emulator -avd hop35 -no-window -no-audio &
JAVA_HOME=/opt/homebrew/opt/openjdk@17 ./gradlew :hopcore:connectedDebugAndroidTest
```

## Uygulama (`android/app`)

```bash
JAVA_HOME=/opt/homebrew/opt/openjdk@17 ./gradlew :app:assembleDebug   # app/build/outputs/apk/debug
```

- `Hop`: tek `HopCore` (uygulama ömrü), `KeystoreSecrets` kaydı, olay akışı (`SharedFlow`).
- `AppVm`: ekran (yükleniyor / kurulum / ana), listeler; olaylar (`online`, `presence`,
  `friend_*`) gelince tazeler. `Model.kt`: çekirdeğin JSON biçimlerinin Kotlin tipleri.
- Ekranlar: `ui/SetupScreen.kt` (kimlik → sunucu → hesap), `ui/MainScreen.kt` (Sohbetler,
  Arkadaş ekle, Ayarlar; tek bildirim alanı), `ui/ChatScreen.kt` (sohbet), `ui/DetailScreens.kt`
  (kişi bilgisi, arşiv, hesap silme). `ChatModel.kt`: olaylardan sohbet durumu (saf, testli).

### Arayüz akış testi (cihazda, gerçek sunucuya karşı)

Bilgisayarda yerel test sunucusu açılır; test kurulum ekranını sürer, hesap açar, aynı süreçte
çekirdekle açılan ikinci hesabı bulup istek gönderir, kabul edilince kişinin çevrimiçi
göründüğünü denetler. Argüman verilmezse test atlanır (CI'da çalışmaz).

```bash
target/debug/hop-server init --dir /tmp/hs && target/debug/hop-server run --dir /tmp/hs --listen 127.0.0.1:47443 --open-registration &
PIN="sha256:$(openssl x509 -in /tmp/hs/cert.pem -outform der | shasum -a 256 | cut -d' ' -f1)"
# Emülatör: 10.0.2.2 bilgisayarın kendisi. Telefon: adb reverse tcp:47443 tcp:47443 ve 127.0.0.1.
./gradlew :app:connectedDebugAndroidTest \
  -Pandroid.testInstrumentationRunnerArguments.hopServer=10.0.2.2:47443 \
  -Pandroid.testInstrumentationRunnerArguments.hopPin=$PIN
```

Telefon kilitliyken etkinlik öne gelmez: kilit açık olmalı (`adb shell svc power stayon usb`
test süresince ekranı açık tutar; sonra `svc power stayon false`).

### Gerçek ağ denemesi (gerçek sunucu, telefon ↔ bilgisayar)

`RealServerTest` telefonda varsayılan sunucuda davet koduyla geçici hesap açar, bilgisayardaki CLI
test hesabına istek gönderir, mesajlaşır ve sonunda hesabı siler; adımları logcat'e `HOPREAL`
etiketiyle yazar. Bilgisayar tarafını `target/realtest/android-real.sh <telefon-nick>` sürer
(isteği kabul eder, `hop online` ile mesajı alır, `hop send` ile cevaplar). Davet kodu VDS'te
`runuser -u hop -- hop-server invite create --dir /var/lib/hop --ttl-hours 6` ile (onayla) üretilir.

```bash
./gradlew :app:connectedDebugAndroidTest \
  -Pandroid.testInstrumentationRunnerArguments.class=hop.app.RealServerTest \
  -Pandroid.testInstrumentationRunnerArguments.hopInvite=<kod> \
  -Pandroid.testInstrumentationRunnerArguments.hopFriend=t_mac5 \
  -Pandroid.testInstrumentationRunnerArguments.hopNick=t_tel6
```

### Arka plan (6.4)

- `HopService`: ön plan servisi; `HopService.enabled/setEnabled` ("Arka planda çevrimiçi kal").
- `Notifier`: kanallar ("Mesajlar", "Arka planda çevrimiçi"), mesaj bildirimi (dokununca
  `MainActivity` → `peer` ekstrası → sohbet), pil optimizasyonu durumu.
- Günlükler: `adb logcat -s hop-core:* hop-ev:*` (çekirdek; düzey `HOP_LOG` ile değiştirilebilir).
- Gerçek deneme: `RealBackgroundTest` (`hopSteps=net,doze` ile adım seçimi) +
  `target/realtest/android-bg.sh <telefon-nick>`; cihaz ayarları (ekran, şarj görünümü, Doze,
  Wi‑Fi) sonunda eski hâline getirilir. Telefon test başlarken kilitsiz olmalı.

### Dosya ve ses (6.5)

- `Media`: seçici içeriğini önbelleğe kopyalama, aç (FileProvider, `res/xml/file_paths.xml`),
  kaydet (SAF), WAV kodlama; `VoiceRecorder` (AudioRecord, 16 kHz), `VoicePlayer` (MediaPlayer).
- Gelen dosyalar: `getExternalFilesDir(null)/gelen` (uygulamaya özel; "Kaydet…" ile dışarı).
- Çekirdek çağrıları `Hop.call` üzerinden ve `Dispatchers.IO`'da yapılmalı (bkz. FAZ6-PLAN §3.5).

### FCM (6.6)

`android/local.properties` (depoya girmez) — Firebase konsolundaki Android uygulamasının
(`hop.p2p`) `google-services.json`'undaki değerler:

```properties
hop.fcm.projectId=<project_info.project_id>
hop.fcm.senderId=<project_info.project_number>
hop.fcm.appId=<client.client_info.mobilesdk_app_id>
hop.fcm.apiKey=<client.api_key.current_key>
```

Sunucu: hizmet hesabı anahtarı VDS'te `/var/lib/hop/fcm.json` (600, hop) → `install.sh`
`--fcm-credentials` ekler. Yerel deneme: `target/realtest/push-local.sh` (emülatör).

### Sürüm (imzalı APK, 6.7)

```bash
JAVA_HOME=/opt/homebrew/opt/openjdk@17 ./gradlew :app:assembleRelease   # app/build/outputs/apk/release
```

- Anahtar: `local.properties` → `hop.signing.storeFile=~/hop-backups/android/hop-release.jks`
  (mutlak yol); parola macOS Anahtar Zinciri `hop-apk-signing` (hesap `hop`). Yoksa sürüm
  APK'sı imzasız çıkar.
- İmza sertifikası SHA-256: `d764fbf4ed8690598161727d1136fbe8eaf5f702a62bd8c60f082b0261710285`
  (`apksigner verify --print-certs` ile karşılaştırılır).
- Küçültme (R8) kapalı: JNA/UniFFI yansıma kullanıyor.
- Uzun oturum testi: `LongSessionTest` (yerel sunucu argümanlarıyla, ~3 dk).
