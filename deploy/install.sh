#!/usr/bin/env bash
# hop-server'ı systemd servisi olarak kurar / günceller (Ubuntu 24.04). Tekrar çalıştırılabilir.
#
#   sudo ./install.sh <hop-server ikilisi> <genel IP>
#
# - `hop` sistem kullanıcısı, /var/lib/hop (veri), /var/backups/hop (yedek)
# - TLS sertifikası ilk kurulumda üretilir; sonra ASLA yeniden üretilmez (istemciler
#   parmak izini sabitler)
# - TURN sırrı coturn ile paylaşılır: /etc/hop/turn.secret → /var/lib/hop/turn.secret
# - UFW: 443/tcp, 3480/udp (NAT tespiti için ikinci STUN portu)
set -euo pipefail

BIN=${1:?hop-server ikilisinin yolu}
PUBLIC_IP=${2:?sunucunun genel IP adresi}
HERE=$(cd "$(dirname "$0")" && pwd)

[ "$(id -u)" = 0 ] || { echo "root olarak çalıştırın" >&2; exit 1; }

id hop >/dev/null 2>&1 || useradd --system --home-dir /var/lib/hop --shell /usr/sbin/nologin hop
install -d -o hop -g hop -m 0700 /var/lib/hop /var/backups/hop

# Çalışan sürümü değiştirmeden önce yedek al (varsa).
if [ -f /var/lib/hop/hop.db ] && [ -x /usr/local/bin/hop-server ]; then
  sudo -u hop /usr/local/bin/hop-server backup --dir /var/lib/hop --to /var/backups/hop --keep 7
fi

install -o root -g root -m 0755 "$BIN" /usr/local/bin/hop-server.new
mv /usr/local/bin/hop-server.new /usr/local/bin/hop-server

if [ ! -f /var/lib/hop/cert.pem ]; then
  sudo -u hop /usr/local/bin/hop-server init --dir /var/lib/hop >/dev/null
fi

if [ -f /etc/hop/turn.secret ]; then
  install -o hop -g hop -m 0600 /etc/hop/turn.secret /var/lib/hop/turn.secret
fi

# FCM ile uyandırma (Faz 6.6): Firebase hizmet hesabı anahtarı varsa açılır. Anahtar yalnızca
# sunucuda, hop kullanıcısına okunur (600); depoya ve istemcilere gitmez.
FCM_ARGS=""
if [ -f /var/lib/hop/fcm.json ]; then
  chown hop:hop /var/lib/hop/fcm.json
  chmod 0600 /var/lib/hop/fcm.json
  FCM_ARGS="--fcm-credentials /var/lib/hop/fcm.json"
fi

install -d -m 0755 /etc/hop
cat > /etc/hop/hop-server.env <<EOF
HOP_LISTEN=0.0.0.0:443
HOP_TURN_URL=turn:${PUBLIC_IP}:3478?transport=udp
HOP_STUN_LISTEN=0.0.0.0:3480
HOP_STUN_ADDRS=${PUBLIC_IP}:3478,${PUBLIC_IP}:3480
HOP_EXTRA_ARGS=${FCM_ARGS}
EOF
chmod 0644 /etc/hop/hop-server.env
chmod 0755 /etc/hop
# turn.secret yalnızca root (coturn kendi ayar dosyasından okur)
[ -f /etc/hop/turn.secret ] && chmod 0600 /etc/hop/turn.secret

install -o root -g root -m 0644 "$HERE/hop-server.service" "$HERE/hop-backup.service" \
  "$HERE/hop-backup.timer" /etc/systemd/system/
systemctl daemon-reload
systemctl enable --now hop-backup.timer >/dev/null
systemctl enable hop-server >/dev/null
systemctl restart hop-server

if command -v ufw >/dev/null && ufw status | grep -q "Status: active"; then
  ufw allow 443/tcp comment 'hop-server WSS' >/dev/null
  ufw allow 3480/udp comment 'hop-server STUN (NAT tespiti)' >/dev/null
fi

sleep 1
systemctl is-active hop-server
echo "İstemcilerin sabitleyeceği parmak izi:"
sudo -u hop /usr/local/bin/hop-server fingerprint --dir /var/lib/hop
