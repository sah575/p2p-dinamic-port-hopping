# Fuzzing

Ağdan gelen ve saldırganın kontrol edebileceği her girdiyi ayrıştıran kod, libFuzzer
(`cargo-fuzz`) ile rastgele ve bozuk girdilerle zorlanır. Hedefler panik, taşma, sonsuz
döngü ve "çöz → kodla → çöz" tutarsızlıklarını arar.

| Hedef | Ne zorlanıyor |
|---|---|
| `packet_open` | Şifreli paket başlığı, AEAD açma, replay penceresi |
| `frames` | Frame ayrıştırıcı + kodla/çöz gidiş-dönüşü |
| `control` | Kontrol mesajları (HOP_ANNOUNCE, PATH_STATS, CONFIG_*, EMERGENCY, REKEY_*) + gidiş-dönüş |
| `hello` | El sıkışma hello payload'ı (kimlik, sertifika, parametreler, zaman damgaları) |
| `identity` | `PublicIdentity` çözme/doğrulama, `PeerId` ayrıştırma |
| `tcp_deframer` | Keyfi parçalara bölünmüş TCP akışından paket ayıklama |
| `arq` | Keyfi MSG / ACK / zaman / yol değişimi dizileriyle güvenilir kanal |
| `session` | **Geçerli şekilde şifrelenmiş** ama içeriği keyfi paketlerle tüm oturum durum makinesi (AUTO, config, rekey, acil durum, PING/PONG...); zamanlayıcının geçmişte kalmaması da denetlenir |

## Çalıştırma

```bash
rustup toolchain install nightly
cargo install cargo-fuzz
fuzz/run_all.sh 60          # her hedef 60 sn (session 3 katı)
cargo +nightly fuzz run -O session -- -max_total_time=600   # tek hedef
```

Bir hata bulunursa girdi `fuzz/artifacts/<hedef>/` altına yazılır; yeniden üretmek için
`cargo +nightly fuzz run <hedef> fuzz/artifacts/<hedef>/<dosya>`.

İç fonksiyonlar (`SessionSecret::from_bytes`, `handshake::fuzz_hello`) yalnızca
`--cfg fuzzing` ile derlenir; normal derlemede dışarı açılmaz.

## Sonuçlar

Bkz. [`docs/FUZZING.md`](../docs/FUZZING.md).
