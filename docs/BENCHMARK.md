# Benchmark: v1 (Python) ↔ v2 (Rust)

Aynı senaryoda, aynı makinede v1 ile v2'nin ölçülü karşılaştırması (issue #21).

![Gidiş-dönüş süresi](benchmark-rtt.svg)

## Özet

| | v1 Python | **v2 Rust** |
|---|---|---|
| Teslim oranı (60 sn içinde) | %2.8 – %80 (hız arttıkça düşüyor) | **%100, her hızda ve modda** |
| Gidiş-dönüş, ortanca | 264 ms – 3.6 sn | **0.17 – 0.23 ms** |
| Gidiş-dönüş, en kötü | 0.9 – 64.5 sn | **0.36 – 4.1 ms** |
| Mesajlar arası en uzun boşluk | TCP: 650–710 ms (port değişimlerindeki el sıkışma), UDP: 4–6 sn (birikmiş kuyruk) | **≈ mesaj aralığı (port değişimi kesinti yaratmıyor)** |
| Bellek (en yüksek) | 21 – 47 MB | **3.5 – 5.1 MB** |
| Teslim edilen mesaj başına CPU | 2.6 – 28 ms | **0.24 – 0.50 ms** |
| Veri kanalı şifreleme | Yok (düz JSON) | ChaCha20-Poly1305 + replay koruması |

Ortanca gecikmede yaklaşık **1.000 – 20.000 kat**, bellekte **6 – 10 kat** fark var. v2 bunu yaparken v1'in yapmadığı şifreleme, kimlik doğrulama ve güvenilir teslim işlerini de yapıyor.

## Senaryo

- **Topoloji:** İki uç aynı süreçte, `127.0.0.1` üzerinden konuşuyor. Ağ gecikmesi her iki sürüme de eşit eklenecek olduğu için ölçülen şey yazılımın kendi maliyeti.
- **Akış:** A sabit hızla 64 baytlık mesaj gönderir, B gelen her mesajı aynen geri yollar, A gidiş-dönüş süresini ölçer.
- **Parametreler:** Port değiştirme aralığı 2 sn, ölçüm 60 sn + 5 sn boşalma süresi. Hız: saniyede 10, 50 ve 200 mesaj. UDP ve TCP modları ayrı (AUTO hariç).
- **Metrikler:**
  - Teslim: 60 + 5 sn içinde geri dönen mesaj oranı.
  - RTT: sadece geri dönen mesajlar üzerinden yüzdelikler (v1'de dönmeyenler hesaba katılmadığı için v1'in gecikmesi olduğundan **iyi** görünür).
  - En uzun boşluk: A'ya art arda gelen iki mesaj arasındaki en uzun süre (port değişimi kesintisi).
  - CPU (user+sys) ve en yüksek bellek: `/usr/bin/time -l` ile, tüm süreç için (iki uç dahil).
- **v1:** Kendi `core/comm_controller.py` sınıfı, mantığına dokunulmadan. Sadece RSA bootstrap atlanıp iki `CommController` ortak parametrelerle başlatıldı. Makinedeki Python 3.9 olduğu için kopyadaki `timing_sync.py` başına `from __future__ import annotations` eklendi (yalnızca tip ipucu sözdizimi).
- **v2:** `crates/hop-bench`; gerçek Noise IK el sıkışması, gerçek soketler, tam şifreleme, `--release` derleme.
- **Ortam:** Apple M5 (10 çekirdek), macOS 26.6, Rust 1.100.0, Python 3.9.6, 2026-11-23.

## Sonuçlar

| Hız | Mod | Sürüm | Teslim | RTT p50 | RTT p95 | RTT p99 | RTT max | En uzun boşluk | CPU | Bellek |
|---:|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| 10/sn | UDP | v1 Python | %39.5 (237/600) | 2.9 sn | 39.2 sn | 48.1 sn | 48.2 sn | 6.2 sn | 2.14 sn | 21.6 MB |
| 10/sn | UDP | **v2 Rust** | %100.0 (600/600) | 0.23 ms | 0.40 ms | 0.50 ms | 0.59 ms | 102 ms | 0.27 sn | 3.5 MB |
| 10/sn | TCP | v1 Python | %80.0 (480/600) | 264 ms | 750 ms | 908 ms | 940 ms | 712 ms | 1.25 sn | 21.3 MB |
| 10/sn | TCP | **v2 Rust** | %100.0 (600/600) | 0.20 ms | 0.33 ms | 0.35 ms | 0.45 ms | 102 ms | 0.30 sn | 3.7 MB |
| 50/sn | UDP | v1 Python | %6.3 (190/3000) | 3.3 sn | 57.6 sn | 60.9 sn | 61.0 sn | 4.0 sn | 4.20 sn | 27.4 MB |
| 50/sn | UDP | **v2 Rust** | %100.0 (3000/3000) | 0.19 ms | 0.22 ms | 0.26 ms | 0.40 ms | 22.28 ms | 0.79 sn | 3.9 MB |
| 50/sn | TCP | v1 Python | %16.9 (506/3000) | 1.0 sn | 1.7 sn | 1.9 sn | 1.9 sn | 670 ms | 1.44 sn | 23.5 MB |
| 50/sn | TCP | **v2 Rust** | %100.0 (3000/3000) | 0.17 ms | 0.20 ms | 0.23 ms | 0.36 ms | 21.89 ms | 1.00 sn | 4.0 MB |
| 200/sn | UDP | v1 Python | %2.8 (338/12000) | 3.6 sn | 61.6 sn | 63.0 sn | 64.5 sn | 4.0 sn | 9.47 sn | 47.4 MB |
| 200/sn | UDP | **v2 Rust** | %100.0 (12000/12000) | 0.18 ms | 0.21 ms | 0.23 ms | 4.08 ms | 12.46 ms | 2.83 sn | 4.9 MB |
| 200/sn | TCP | v1 Python | %4.0 (482/12000) | 1.2 sn | 1.9 sn | 2.4 sn | 2.5 sn | 646 ms | 1.88 sn | 29.9 MB |
| 200/sn | TCP | **v2 Rust** | %100.0 (12000/12000) | 0.17 ms | 0.19 ms | 0.21 ms | 0.72 ms | 12.30 ms | 3.71 sn | 5.1 MB |

Ham sonuçlar: [`bench/results/`](../bench/results/).

## Neden bu kadar fark var? (v1'in yapısal sınırları)

Fark Python ↔ Rust dil hızından değil, büyük ölçüde **tasarımdan** geliyor:

1. **Saniyede en fazla ~20 paket okuyabiliyor.** v1'in ana döngüsü her turda `time.sleep(0.05)` ile bekliyor (`comm_controller.py:180`) ve `_handle_io` her turda soketten **tek bir** paket okuyor (`:396`, `:404`). Saniyede 10 mesajda bile ACK'ler, geri gelen mesajlar ve heartbeat'lerle gelen paket sayısı bu sınırı aşıyor. Kuyruk sürekli büyüyor, gecikme dakikaya yaklaşıyor ve mesajların çoğu süre içinde yetişemiyor.
2. **Bloklayan okuma.** Soket zaman aşımları 200 ms (`:271`, `:291`, `:319`); veri yokken döngü her turda 200 ms daha bekliyor.
3. **Port değişiminde bloklayan TCP el sıkışması.** Yeni port için `accept`/`connect` ana döngünün içinde yapılıyor; başarısız denemelerde 0.5–1 sn bekleniyor (`:259`, `:304–305`). Her hop'ta ~650–710 ms kesinti buradan geliyor.
4. **UDP'de her paket için log satırı ve JSON.** Her UDP gönderimi INFO logu yazıyor; her mesaj JSON olarak kodlanıp çözülüyor.

v2'de karşılıkları:
- Olay güdümlü tokio döngüsü var; uyumak yerine paket, komut ya da zamanlayıcı olunca uyanıyor.
- Her soketin kendi okuma görevi var.
- Yeni port, adım başlamadan önce açılıyor (make-before-break); kopma olursa eski yoldan devam ediliyor (geç hop).
- Sabit düzenli ikili paket formatı kullanılıyor.

## Adil karşılaştırma notları

- **v2 daha fazla iş yapıyor:** Her paket şifreleniyor ve doğrulanıyor, replay penceresi işletiliyor, ARQ, PATH_STATS ve saat düzeltmesi çalışıyor. v1'in veri kanalı şifresiz.
- **Yük altında CPU:** 200 msg/sn TCP'de v2 toplamda daha fazla CPU harcıyor (3.71 sn ↔ 1.88 sn), çünkü v1 mesajların yalnızca %4'ünü işleyebildi. Teslim edilen mesaj başına v2 ~12 kat daha az CPU kullanıyor.
- **Localhost** gerçek ağ gecikmesini içermez. LAN'da her iki sürüme de aynı ağ gecikmesi (Mac ↔ Linux ölçümlerinde birkaç ms) eklenir; v1'in yapısal sınırları değişmez.
- **v1'in RTT yüzdelikleri** sadece teslim edilen mesajlardan hesaplandığı için olduğundan iyi görünür (hayatta kalan yanlılığı).
- Tek makine, tek koşu. Sayılar mutlak değil, büyüklük mertebesi olarak okunmalı.

## Tekrar üretme

```bash
cargo build --release -p hop-bench
```

```bash
bench/run_all.sh <v1 klasörü (core/ içeren)> 60
```

```bash
python3 bench/report.py
```

Tek bir v2 koşusu: `target/release/hop-bench --mode udp --rate 50 --duration 60`
