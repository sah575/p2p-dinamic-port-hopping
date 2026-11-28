# Sunucu kurulumu (hop-server + coturn)

Hedef: Ubuntu 24.04 VDS, genel IPv4 doğrudan ağ arayüzünde. Ayrıntılı tasarım:
[docs/FAZ2-PLAN.md §9](../docs/FAZ2-PLAN.md).

## İkili

Linux x86_64 ikilileri GitHub Actions'ta derlenir (`.github/workflows/release.yml`):

```bash
gh workflow run release.yml
gh run download <run-id> --name hop-linux-x86_64     # hop-server, hop, SHA256SUMS
shasum -a 256 -c SHA256SUMS
```

## Kurulum / güncelleme

```bash
scp hop-server SHA256SUMS deploy/* root@SUNUCU:/root/hop-deploy/
ssh root@SUNUCU 'cd /root/hop-deploy && grep hop-server SHA256SUMS | sha256sum -c - \
  && bash install.sh /root/hop-deploy/hop-server <GENEL_IP>'
```

`install.sh` tekrar çalıştırılabilir:

- `hop` sistem kullanıcısı; veri `/var/lib/hop`, yedekler `/var/backups/hop` (0700)
- güncellemeden önce veritabanı yedeği alır
- TLS sertifikasını **yalnızca ilk kurulumda** üretir. Parmak izi değişirse tüm istemciler
  bağlanamaz; `/var/lib/hop/cert.pem` ve `key.pem` yedeklenmeli
- coturn sırrını (`/etc/hop/turn.secret`) `hop` kullanıcısına kopyalar
- `hop-server.service` (443/tcp, kapalı kayıt, `--turn-url turn:<IP>:3478?transport=udp`)
  ve günlük `hop-backup.timer` (03:30, 7 yedek)
- ikinci STUN portu `3480/udp` (NAT tespiti; coturn 3478 ile birlikte istemcilere `welcome` ile bildirilir)
- UFW: 443/tcp, 3480/udp

## Günlük işler

```bash
sudo -u hop hop-server invite create --dir /var/lib/hop [--ttl-hours 72]   # davet kodu
sudo -u hop hop-server invite list   --dir /var/lib/hop
sudo -u hop hop-server fingerprint   --dir /var/lib/hop                   # istemcilere verilecek
systemctl status hop-server ; journalctl -u hop-server -f
systemctl start hop-backup.service                                       # elle yedek
```

### Hesapları temizleme (ör. test hesapları)

```bash
systemctl start hop-backup.service                                         # önce yedek
sudo -u hop hop-server account list   --dir /var/lib/hop                   # hepsi
sudo -u hop hop-server account list   --dir /var/lib/hop --prefix t_       # `_` joker değil
sudo -u hop hop-server account delete --dir /var/lib/hop t_alice e2e_bob   # yalnızca gösterir
sudo -u hop hop-server account delete --dir /var/lib/hop t_alice e2e_bob --yes
```

Hedef nickname (`@` olabilir) ya da peer_id olabilir; biri bulunamazsa hiçbiri silinmez.
Silinen hesabın arkadaşlıkları ve bekleyen istekleri de silinir, nickname 30 gün kimseye
verilmez. Sunucu çalışırken güvenlidir; ama o an bağlı olan hesabın bağlantısı düşmez ve
arkadaşlarına canlı bildirim gitmez (listelerini yenileyince görmezler).

Şema v3'e geçiş (hesap silme) ilk açılışta kendiliğinden yapılır; eski ikili v3 veritabanını
açmaz, geri dönmek için güncelleme öncesi yedek kullanılır.

İstemci: `hop server set <IP>:443 --pin sha256:…`, `hop register <nick> --invite KOD`.

## Güvenlik notları

- hop-server yalnızca `CAP_NET_BIND_SERVICE` ile çalışır; sistem salt okunur, yalnızca
  `/var/lib/hop` yazılabilir, sistem çağrısı filtresi ve bellek/görev sınırları var
  (`systemd-analyze security hop-server`: 1.6).
- TURN sırrı iki yerde: coturn ayarı (`/etc/turnserver.conf`, kaynak `/etc/hop/turn.secret`)
  ve `/var/lib/hop/turn.secret`. Sır değiştirilirse ikisi birlikte güncellenip iki servis
  yeniden başlatılmalı.
- Sunucu mesaj içeriği görmez; logda yalnızca bağlantı/kimlik olayları vardır.

## Sıkılaştırma (2026-11-28, #55)

Salt okunur denetimden sonra kullanıcı onayıyla VDS'te uygulananlar (her biri doğrulandı):

| Alan | Yapılan | Geri alma |
|---|---|---|
| Eski servis | `harvester-relay` kaldırıldı (birim, `harvester` kullanıcısı; uygulama `/root/harvester-relay.bak`), UFW 7778/udp kapandı, .NET paketleri kaldırıldı, `winbind` durduruldu | `.bak` klasörü |
| SSH | `/etc/ssh/sshd_config.d/01-hardening.conf`: yalnız anahtar, `X11Forwarding no`, `LoginGraceTime 30`, `MaxAuthTries 3` (uygulanırken 3 dk'lık otomatik geri alma zamanlayıcısıyla) | dosyayı sil, `systemctl reload ssh` |
| fail2ban | `/etc/fail2ban/jail.d/hop-hardening.local`: tekrar edenlere giderek uzayan ban (en çok 1 hafta), `recidive` (günde 3 ban → 1 hafta) | dosyayı sil, `fail2ban-client reload` |
| coturn ayarı | `denied-peer-ip=<sunucunun kendi IP'si>` (relay ile sunucunun kendi portlarına erişilemez), `no-software-attribute`, `no-rfc5780`, `no-stun-backward-compatibility`, `response-origin-only-with-rfc5780`, `bps-capacity=50000000`; özel ağ aralıkları zaten yasaktı | `/root/turnserver.conf.bak-20261128` |
| coturn systemd | `coturn.service.d/hop-hardening.conf` kısıtlamaları: maruziyet puanı 8.8 → 2.9 | `systemctl revert coturn` |
| hop-server systemd | `ProtectProc=invisible`, `ProcSubset=pid`, `RemoveIPC=yes` (bu depodaki birim): 1.6 → 1.4 | önceki birim |
| Dosya izinleri | `/var/lib/hop/*` 0600 | — |
| Güncelleme | çekirdek 7.0.0-44 ile yeniden başlatıldı; `52hop-unattended-reboot`: çekirdek güncellemesinden sonra 04:30'da kendiliğinden yeniden başlar | dosyayı sil |
| Yedek | günlük DB yedekleri Mac'e çekildi (`~/hop-backups`, yalnız sahibi okur; `rsync -a -e "ssh -o BatchMode=yes" root@<VDS>:/var/backups/hop/ ~/hop-backups/`), `cert.pem` de. **TLS özel anahtarı sunucudan çıkarılmadı** (bkz. aşağı) | — |

Doğrulama: canlı TURN tahsisi (`hop-net` `live_turn` testi, `hop turn` ile alınan kısa ömürlü kimlikle), `hop nat`, hesapla bağlanma; yeniden başlatmadan sonra hepsi tamam.

Açık kalanlar:
- **TLS özel anahtarı yedeği:** `key.pem` kaybolursa yeni sertifika = yeni parmak izi; bütün istemcilerde sunucu yeniden sabitlenmeli. Yedeklemek anahtarı sunucu dışına çıkarmak demek; parolayla şifreli (`age -p`) bir kopya önerilir — sahibinin kararı.
- **Sunucu dışı yedek otomatik değil:** yukarıdaki `rsync` elle ya da Mac'te zamanlanmış işle çalıştırılmalı.
- Kod tarafı (hop-server) yapıldı, **yeni sürüm sunucuya yüklenince** geçerli:
  - Aynı anda en çok 2000 bağlantı, IP başına 32 (`max_connections`, `max_conns_per_ip`); TLS ve WebSocket el sıkışması 5 sn (`handshake_timeout`); `accept` hatasında üstel bekleme.
  - Arama (dakikada 30) ve arkadaşlık isteği (saatte 20) sınırları **hesaba** bağlı: yeniden bağlanmak sıfırlamaz.
  - Başarısız kimlik doğrulama ve geçersiz davet IP ile günlüğe yazılır (`hop-auth-fail: … ip=…`); IP başına saatte 20'den fazlası o IP'yi bir süre kilitler. İstenirse fail2ban süzgeci: `journalctl -u hop-server` içinde `hop-auth-fail` satırları.
  - İkili WebSocket çerçevesi bağlantıyı kapatır (sınırsız hata cevabı üretilemez).
  - STUN: tablo dolunca sıfırlanmaz (yalnız boşta kovalar atılır, yer yoksa yeni IP'ye cevap yok), genel tavan saniyede 2000 cevap, `SOFTWARE` alanı yok.
  - rustls "Illegal SNI" uyarıları susturuldu (`info,rustls=error`).

## FCM ile uyandırma (Faz 6.6)

Firebase konsolu → Proje ayarları → Hizmet hesapları → "Yeni özel anahtar oluştur". Dosya
**gizli**: yalnızca sunucuya, içeriği gösterilmeden kopyalanır ve yerel kopyası silinir:

```bash
ssh root@<VDS> 'install -o hop -g hop -m 600 /dev/stdin /var/lib/hop/fcm.json' < <anahtar>.json
```

Sonra `install.sh` yeniden çalıştırılır; `/var/lib/hop/fcm.json` varsa sunucu
`--fcm-credentials` ile başlar (günlükte "FCM ile uyandırma açık"). Kapatmak için dosyayı silip
`install.sh`'i yeniden çalıştırın.
