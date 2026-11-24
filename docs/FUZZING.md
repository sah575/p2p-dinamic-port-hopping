# Fuzzing sonuçları

Ağdan gelen ve saldırganın kontrol edebileceği her girdiyi işleyen kod, libFuzzer
(`cargo-fuzz`) ile rastgele ve bozuk girdilerle zorlandı (issue #22). Hedefler ve çalıştırma:
[`fuzz/README.md`](../fuzz/README.md).

## Sonuç: hata bulunmadı

Hiçbir hedefte çökme (panik), taşma, sonsuz döngü, "çöz → kodla → çöz" tutarsızlığı ya
da zamanlayıcı ihlali bulunmadı. `fuzz/artifacts/` boş.

| Hedef | Toplam süre | Denenen girdi | Kapsam (kenar) | Not |
|---|---:|---:|---:|---|
| `packet_open` | 1 dk | 6.6 milyon | 310 | |
| `frames` | 1 dk | 12.9 milyon | 391 | |
| `control` | 1 dk | 26.1 milyon | 438 | |
| `hello` | 1 dk | 24.5 milyon | 198 | |
| `identity` | 1 dk | 8.1 milyon | 770 | |
| `tcp_deframer` | 1 dk | 12.2 milyon | 98 | |
| `arq` | 6.5 dk | ~2.5 milyon | 685 | 1 dk'da doyuma ulaştı; uzun tur yeni yol bulmadı |
| `session` | 15 dk | ~2.5 milyon | 2022 | İlk 3 dk'da 1906, uzun turda 2022'ye çıktı |
| `stun` | 1 dk | 21.5 milyon | 382 | Faz 3.1 (2026-11-24): çözme + yeniden kodlayınca aynı öznitelikler |
| `turn` | 1 dk | 9.3 milyon | 310 | Faz 3.6: sunucudan keyfi paket + zamanlayıcılar |

- Kısa hedeflerin sayıları libFuzzer'ın kendi istatistiğidir.
- `arq` ve `session` için toplam girdi, saniyedeki çalıştırma hızından tahmindir (≈). Uzun turun istatistiği, çalıştırma betiğindeki bir okuma hatası nedeniyle kaydedilemedi; betik düzeltildi. Hata tespiti etkilenmedi: libFuzzer her çökmede `artifacts/` altına girdi yazar ve orası boştur.
- Ortam: Apple M5, macOS 26.6, `rustc 1.102.0-nightly (137d1d494 2026-11-22)`, cargo-fuzz 0.13.2, libFuzzer + AddressSanitizer (`-O` ile optimize).

## Neden önemli

- **Ağ girdisi:** Paket, frame, kontrol mesajı ve TCP akışı ayrıştırıcıları doğrudan ağdan gelen baytları işler. Bunlarda bir panik, uzaktan bir **DoS** (oturumu çökertme) demek olurdu. Şifreli paketlerde AEAD doğrulaması önce yapıldığı için bu kod yalnızca doğrulanmış karşı taraftan gelen veriyi görür. Yine de hatalı ya da kötü niyetli bir karşı tarafa karşı sağlam olmalıdır.
- **`session` hedefi** karşı tarafın anahtarlarıyla **geçerli şekilde şifrelenmiş**, ama içeriği keyfi paketler gönderir. Böylece AEAD'yi geçen bir saldırganın ulaşabileceği tüm yolları zorlar: güvenilir kanal, AUTO müzakeresi, config değişikliği, anahtar yenileme, acil durum, PING/PONG saat düzeltmesi.
- **Gidiş-dönüş tutarlılığı:** `frames`, `control`, `hello`, `identity` hedeflerinde başarıyla çözülen her girdinin yeniden kodlanıp aynı değere çözülmesi denetlendi. Böylece iki tarafın aynı baytları farklı yorumlaması (ayrışma) riski azalır.

## Sınırlar

- Fuzzing hata bulamaması, hata olmadığının kanıtı değildir. Kapsam, ayrıştırıcılarda yüksek (çoğunda birkaç saniyede doyuma ulaştı); oturum durum makinesinde zaman/sıra kombinasyonları çok fazla olduğundan daha uzun koşular yararlı olur.
- Noise el sıkışmasının kendisi (snow) ve kriptografik kütüphaneler fuzz'lanmadı; onlar kendi projelerinde denetleniyor. Burada fuzz'lanan, bizim yazdığımız kod.
- Ağ sürücüsü (tokio, `hop-net`) fuzz kapsamında değil; o katman ayrıştırma yapmıyor, baytları çekirdeğe iletiyor.
- CI'da fuzzing çalıştırılmıyor (nightly + uzun süre gerektiriyor). Önemli değişikliklerden sonra `fuzz/run_all.sh` elle çalıştırılmalı.
