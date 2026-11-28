#!/bin/sh
# Sunucudaki günlük hop veritabanı yedeklerini bu makineye çeker (sunucu dışı yedek, #55).
# Kullanım: pull-backups.sh [root@SUNUCU] [HEDEF_KLASÖR]   (launchd ile günde bir)
# Yalnızca anahtarla SSH (BatchMode); 60 günden eski yerel kopyalar silinir.
set -eu
HOST=${1:-root@188.132.198.43}
DEST=${2:-$HOME/hop-backups}
mkdir -p "$DEST"
chmod 700 "$DEST"
echo "$(date '+%F %T') çekiliyor: $HOST"
rsync -a -e "ssh -o BatchMode=yes -o ConnectTimeout=20" "$HOST:/var/backups/hop/" "$DEST/"
chmod 600 "$DEST"/hop-*.db
find "$DEST" -name 'hop-*.db' -mtime +60 -delete
LAST=$(ls -t "$DEST"/hop-*.db | head -1)
if command -v sqlite3 >/dev/null 2>&1; then
  echo "son yedek $(basename "$LAST"): $(sqlite3 "$LAST" 'PRAGMA integrity_check')"
fi
