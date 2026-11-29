<p align="center"><img src="assets/icon/hop4z-macos-1024.png" width="128" alt="hop4z"></p>

# hop4z — P2P dinamik port hopping

[English](README.md) · **Türkçe**

İki cihaz arasında uçtan uca şifreli mesajlaşma. Kullanılan port, zaman adımlarına göre
dışarıdan tahmin edilemeyecek şekilde sürekli değişir (Moving Target Defense). Mesajlar
sunucudan geçmez ve sunucuda tutulmaz; sunucu yalnızca tanışma (kullanıcı adı → anahtar) ve
bağlantı kurulumu içindir. LAN'da ve WAN'da (NAT arkası, mobil veri, relay) çalışır.

Çankaya Üniversitesi bitirme projesi; **araştırma prototipi**. Masaüstü (macOS, Linux),
Android, komut satırı ve sunucu aynı Rust çekirdeğini kullanır. Örnek sunucu davetle kayıt
alır.

- Uçtan uca şifreleme: Noise IK/XX el sıkışması, ChaCha20-Poly1305, kesintisiz anahtar yenileme
- Port hopping: senkron çizelge, make-before-break geçiş, koordineli acil durum portu
- NAT geçişi: STUN, hole punching, NAT türüne göre adım başı ölçüm, TURN relay
- Mesajlaşma: süreli (iz bırakmayan) mesajlar, yanıt, yerel şifreli arşiv, P2P dosya ve sesli mesaj
- Android: arka plan servisi, FCM ile içeriksiz uyandırma, Keystore'da kimlik

Tasarım: [docs/protocol-v2.md](docs/protocol-v2.md) · Yol haritası panosu: [docs/ROADMAP.md](docs/ROADMAP.md) · Faz 2 planı: [docs/FAZ2-PLAN.md](docs/FAZ2-PLAN.md) · Ölçümler (v1 ↔ v2): [docs/BENCHMARK.md](docs/BENCHMARK.md) · Fuzzing: [docs/FUZZING.md](docs/FUZZING.md)

## Yapı

| Crate | Görevi |
|---|---|
| `crates/hop-core` | I/O içermeyen protokol çekirdeği: port çizelgesi, anahtarlar, paket formatı, ARQ, durum makinesi |
| `crates/hop-net` | Ağ katmanı: UDP/TCP, STUN, hole punching, TURN relay, sinyal istemcisi |
| `crates/hop-app` | Uygulama çekirdeği (arayüzden bağımsız): kişiler ve güven, çevrimdışı kuyruk, sunucu üzerinden oturum, çok oturumlu düğüm (`Node`); CLI ve masaüstü ortak |
| `crates/hop-cli` | Komut satırı istemcisi (`hop`), `hop-app` üzerinde ince kabuk |
| `crates/hop-service` | Arayüz komutları ve olaylar (masaüstü ve Android ortak JSON sözleşmesi) |
| `crates/hop-ffi` | Android bağlamaları (UniFFI → Kotlin) |
| `android/` | Android uygulaması (Kotlin + Jetpack Compose): [docs/ANDROID.md](docs/ANDROID.md) |
| `desktop/` | Masaüstü uygulaması (Tauri 2 + Svelte; ayrı workspace). Hazır paketler (`.dmg`, `.deb`, AppImage) ve kaynaktan derleme: [docs/DESKTOP.md](docs/DESKTOP.md) |
| `crates/hop-proto` | Sunucu ↔ istemci ortak protokolü: JSON mesajları, TLS parmak izi sabitleme, WSS bağlantısı |
| `crates/hop-server` | Rendezvous / sinyal sunucusu (`hop-server init / run / invite / fingerprint`) |
| `crates/hop-bench` | v1 ↔ v2 ölçüm aracı (`bench/` betikleriyle) |

## Kurulum

Rust araç zinciri (bir kez):

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

Derleme ve test:

```bash
cargo build
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --all
```

## Kullanım (LAN)

Her iki bilgisayarda:

```bash
cargo build --release
./target/release/hop init        # kimlik üret (gizli anahtarlar Keychain / Secret Service'te)
```

Cihazları **eşleştirin** (bir kez). Bir taraf bekler, diğeri onun IP'sini verir:

```bash
./target/release/hop pair
```

```bash
./target/release/hop pair 192.168.1.22
```

İki ekranda aynı 6 haneli doğrulama kodu görünür. Kodları karşılaştırın (telefonla, yüz yüze); aynıysa iki tarafta da onaylayıp kişiye bir ad verin. Kişi yalnızca iki taraf da onaylarsa kaydedilir. Kodlar farklıysa araya biri girmiş olabilir; onaylamayın.

Gizli anahtarlar varsayılan olarak işletim sisteminin anahtar zincirinde (macOS Keychain, Linux Secret Service) saklanır; yoksa `~/.hop/identity` dosyasına (0600) yazılır. `hop key-store` nerede olduklarını gösterir, `hop key-store keyring` / `hop key-store file` taşır. Eski sürümle oluşturulmuş kimlikler dosyada kalır; `hop key-store keyring` ile taşınabilir.

Alternatif olarak kimlik metinleri elle de eklenebilir (`hop id` çıktısındaki `hop2:...` metni): `./target/release/hop add ali hop2:....`

Elle (ya da ileride sunucudan) eklenen kişiler **doğrulanmamış** başlar. İki taraf da `hop verify <ad>` çalıştırıp ekrandaki 25 haneli güvenlik numarasını telefonda ya da yüz yüze karşılaştırmalı; aynıysa onaylanır. `hop contacts` doğrulanmış kişileri ✓ ile gösterir. `hop pair` ile eklenenler zaten doğrulanmıştır.

Bir taraf dinler, diğeri bağlanır:

```bash
./target/release/hop listen
```

```bash
./target/release/hop connect ali 192.168.1.22
```

### Ağ / güvenlik duvarı notları

- Gereken portlar: **55000/tcp** (sadece dinleyen tarafta, el sıkışma için) ve **20000–32767/udp** (her iki tarafta, hop portları).
- Linux (ufw varsa): `sudo ufw allow 55000/tcp && sudo ufw allow 20000:32767/udp`
- macOS güvenlik duvarı açıksa ilk `hop listen`'da çıkan "gelen bağlantılara izin ver" sorusuna izin verin.
- Misafir ağları ve "istemci izolasyonu" açık router'lar cihazların birbirini görmesini engeller.
- **Linux Wi-Fi güç tasarrufu** gecikmeyi artırır ve bağlantıyı aralıklı koparır. Kapatmak için:
  `sudo iw dev wlan0 set power_save off`. Kalıcı olarak (NetworkManager): `/etc/NetworkManager/conf.d/wifi-powersave-off.conf` içine `[connection]` ve `wifi.powersave = 2` yazıp NetworkManager'ı yeniden başlatın.

Test edilen ortam: macOS ↔ Kali Linux, aynı Wi-Fi (#12).

**Acil durum denemesi:** Bir port engellendiğinde iki taraf koordineli olarak yedek (acil) porta geçer. Root gerektirmeden denemek için bir tarafta `HOP_DEBUG_BLOCK_STEPS=3,4 ./target/release/hop listen` çalıştırın: 3. ve 4. adımların ana yoluna gelen paketler düşürülür, logda `⚠ acil durum` satırları görünür ve mesajlar kaybolmaz.

Sohbette `/status` anlık port/adım/ağ bilgisini gösterir. `/mode auto|udp|tcp` ve `/set port-range MIN-MAX` ayarları iki tarafta birlikte değiştirir (karşı taraf kabul eder, 3 adım sonra yürürlüğe girer). `/help` tüm komutları listeler, `/quit` çıkış yapar. Oturum anahtarları 30 dakikada bir kesintisiz yenilenir (`--rekey-interval <sn>` ile değiştirilebilir). `--interval <sn>` port değiştirme aralığını belirler (varsayılan 10). `--mode` taşımayı seçer: `auto` (varsayılan; her adımda ağ ölçümüne göre TCP ya da UDP, iki taraf aynı kararı uygular), `udp` ya da `tcp` (her adımda bir taraf dinler, diğeri bağlanır). Aynı makinede iki kimlikle denemek için `--home <klasör>` kullanın. Ayrıntılı log için `RUST_LOG=debug`.

## Sunucu

```bash
cargo build --release -p hop-server
hop-server init --dir /var/lib/hop          # sertifika + veritabanı; parmak izini yazdırır
hop-server run  --dir /var/lib/hop --listen 0.0.0.0:443
hop-server invite create --dir /var/lib/hop # tek kullanımlık davet kodu (72 saat)
hop-server invite list   --dir /var/lib/hop
hop-server account list  --dir /var/lib/hop [--prefix t_]          # nickname, peer_id, açılış, son görülme
hop-server account delete --dir /var/lib/hop t_alice [peer_id …]   # yalnızca gösterir; silmek için --yes
hop-server turn-secret   --dir /var/lib/hop # coturn static-auth-secret
# TURN açmak için: run ... --turn-url 'turn:<ip>:3478?transport=udp'
```

İstemciler sunucuya `sha256:…` parmak iziyle bağlanır (sertifika otoritesi yok). `init` mevcut sertifikanın üzerine yazmaz; parmak izi değişirse istemciler bağlanamaz.

### İstemci: sunucu üzerinden

```bash
hop server set 188.132.198.43:443 --pin sha256:…   # sunucu yöneticisinden
hop register alice --invite ABCD-EFGH-IJKL-MNOP
hop find bob                  # PeerId + güvenlik numarası
hop request bob               # bob: hop requests → hop accept alice
hop verify bob                # numarayı telefonda/yüz yüze karşılaştır
hop friends                   # ● çevrimiçi / ○ çevrimdışı
hop online                    # (bob) bekler, arkadaşlardan gelen bağlantıyı kabul eder
hop connect bob               # (alice) sunucu üzerinden doğrudan şifreli oturum
hop send bob "akşam görüşürüz" # bob çevrimdışıysa ⏳ kuyruğa; çevrimiçi olunca teslim
hop outbox                    # ⏳ kuyrukta · ✓ gönderildi · ✓✓ karşıya ulaştı
hop inbox                     # gelen mesajlar
hop account delete            # ne silineceğini gösterir; --yes ile hesap + bu cihazdaki profil silinir
```

Hesap silme geri alınamaz: sunucudaki hesap, arkadaşlıklar ve bekleyen istekler silinir, kullanıcı adı 30 gün kimseye verilmez; ardından bu cihazdaki kimlik, kişiler ve mesaj verileri silinir (sunucu ayarı kalır).

Doğrudan yol bulunamazsa (ör. iki taraf da operatör NAT'ı arkasında) sunucunun TURN relay'i kullanılır; içerik yine uçtan uca şifrelidir. Kurulum ve sertleştirme: [deploy/README.md](deploy/README.md).

## Durum

| Faz | Kapsam | Durum |
|---|---|---|
| 1 | Çekirdek protokol ve LAN | ✅ |
| 2 | Sunucu (rendezvous, arkadaşlık, çevrimdışı kuyruk) | ✅ |
| 3 | WAN: STUN, hole punching, relay | ✅ |
| 4 | Masaüstü uygulaması | ✅ |
| 5 | Süreli mesajlar, yanıt, arşiv, dosya, sesli mesaj | ✅ |
| 6 | Android (hop4z, `android-v0.1.0`) | ✅ |
| 7 | Sesli arama | Planlandı |

Ayrıntı: [docs/ROADMAP.md](docs/ROADMAP.md).

## Güvenlik

Güvenlik açıklarını herkese açık issue yerine özel olarak bildirin: [SECURITY.md](SECURITY.md).

## Lisans

İsteğinize göre şunlardan biriyle lisanslanmıştır:

- Apache License 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT License ([LICENSE-MIT](LICENSE-MIT))

Aksi açıkça belirtilmedikçe, bu projeye gönderdiğiniz her katkı (Apache-2.0'da tanımlandığı
anlamıyla) ek koşul olmadan yukarıdaki gibi çift lisanslanmış kabul edilir.
