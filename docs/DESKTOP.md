# hop masaüstü uygulaması — kurulum

Faz 4 (masaüstü). Uygulama macOS 11+ (Apple Silicon ve Intel) ve Linux (x86_64) için
paketlenir. Paketler **imzasızdır** (Apple geliştirici hesabı yok; karar K9), bu yüzden
ilk açılışta işletim sistemi bir kez uyarır.

## Paketleri indirme

GitHub Actions → **Masaüstü paketleri** iş akışı (elle başlatılır ya da `v*` etiketiyle) →
son çalıştırmanın **Artifacts** bölümü:

| Dosya | Sistem |
|---|---|
| `hop_<sürüm>_universal.dmg` (`hop-macos`) | macOS 11+, Apple Silicon ve Intel |
| `hop_<sürüm>_amd64.deb` (`hop-linux`) | Debian, Ubuntu, Kali (x86_64) |
| `hop_<sürüm>_amd64.AppImage` (`hop-linux`) | Çoğu Linux dağıtımı, kurulumsuz |

Her pakette `SHA256SUMS` vardır: `shasum -a 256 -c SHA256SUMS`.

## macOS

1. `.dmg`'yi aç, **hop**'u **Uygulamalar** klasörüne sürükle.
2. İlk açılışta: Uygulamalar'da **hop**'a **sağ tık → Aç → Aç**. (Çift tıklarsan "doğrulanamadı"
   uyarısı çıkar; sağ tıkla açmak bu uyarıyı bir kez geçer.)
3. macOS 15+ bazen bu seçeneği göstermez: **Sistem Ayarları → Gizlilik ve Güvenlik → yine de aç**.
   Ya da Terminal'de: `xattr -dr com.apple.quarantine /Applications/hop.app`

Uygulama ad-hoc imzalıdır (paket bütünlüğü doğrulanır) ama Apple tarafından onaylanmamıştır.

## Linux

**.deb** (Debian/Ubuntu/Kali):

```bash
sudo apt install ./hop_0.1.0_amd64.deb
```

Uygulamalar menüsünde **hop** olarak görünür. Kaldırmak için `sudo apt remove hop`.

**.AppImage** (kurulumsuz):

```bash
chmod +x hop_0.1.0_amd64.AppImage
./hop_0.1.0_amd64.AppImage
```

## İlk açılış

1. **Kimlik:** bu cihaz için anahtar çifti oluşturulur; gizli anahtar işletim sisteminin anahtar
   zincirinde (macOS Anahtar Zinciri, Linux Secret Service) ya da yoksa 0600 izinli dosyada
   saklanır.
2. **Sunucu:** varsayılan sunucu hazır gelir (parmak izi uygulamada gömülü); başka sunucu da
   girilebilir.
3. **Hesap:** kullanıcı adı ve davet kodu (sunucu kapalı; davet sunucu yöneticisinden).
4. **Arkadaş ekle:** kullanıcı adıyla istek ya da **QR** (yan yanayken; tek adımda doğrulanmış).

Veriler `~/.hop` klasöründedir (komut satırı istemcisi `hop` ile ortak). Başka bir klasör için
uygulamayı `HOP_HOME=/yol` ortam değişkeniyle başlat.

Pencere kapatılınca uygulama **tepside çevrimiçi kalır** (mesaj almaya devam eder); tamamen
kapatmak için tepsi simgesi → **Çık**.

## Kaynaktan derleme

Gerekenler: Rust (stable), Node.js 20+, Linux'ta
`libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev libxdo-dev`.

```bash
cd desktop/ui-src && npm ci && cd ..
./ui-src/node_modules/.bin/tauri build                 # tüm paketler
./ui-src/node_modules/.bin/tauri build --bundles dmg   # yalnızca .dmg
cargo run                                              # geliştirme (önce: npm --prefix ui-src run build)
```
