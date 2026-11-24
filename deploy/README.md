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

İstemci: `hop server set <IP>:443 --pin sha256:…`, `hop register <nick> --invite KOD`.

## Güvenlik notları

- hop-server yalnızca `CAP_NET_BIND_SERVICE` ile çalışır; sistem salt okunur, yalnızca
  `/var/lib/hop` yazılabilir, sistem çağrısı filtresi ve bellek/görev sınırları var
  (`systemd-analyze security hop-server`: 1.6).
- TURN sırrı iki yerde: coturn ayarı (`/etc/turnserver.conf`, kaynak `/etc/hop/turn.secret`)
  ve `/var/lib/hop/turn.secret`. Sır değiştirilirse ikisi birlikte güncellenip iki servis
  yeniden başlatılmalı.
- Sunucu mesaj içeriği görmez; logda yalnızca bağlantı/kimlik olayları vardır.
