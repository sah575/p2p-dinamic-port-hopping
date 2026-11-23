#!/usr/bin/env bash
# GitHub Projects panosunu docs/ROADMAP.md'deki görevlerle kurar.
#
# Gerekli: gh (giriş yapılmış, `project` yetkisiyle) ve jq.
#   gh auth login
#   gh auth refresh -s project
#
# Tekrar çalıştırmak güvenlidir: var olan etiket, milestone, issue ve pano yeniden
# oluşturulmaz; sadece eksikler eklenir ve durumlar güncellenir.
#
# Kullanım:  scripts/create-github-board.sh
#            REPO=baska/depo scripts/create-github-board.sh

set -euo pipefail

REPO="${REPO:-sah575/p2p-dinamic-port-hopping}"
OWNER="${REPO%%/*}"
PROJECT_TITLE="${PROJECT_TITLE:-Hop v2 Yol Haritası}"

command -v gh >/dev/null || { echo "gh bulunamadı: brew install gh"; exit 1; }
command -v jq >/dev/null || { echo "jq bulunamadı"; exit 1; }
gh auth status >/dev/null 2>&1 || { echo "Önce: gh auth login && gh auth refresh -s project"; exit 1; }

# ---------------------------------------------------------------- etiketler
label() { gh label create "$1" --color "$2" --description "$3" --repo "$REPO" --force >/dev/null; }
echo "• Etiketler"
label "faz-1"     "1f6feb" "Faz 1 — Çekirdek ve LAN"
label "faz-2"     "8250df" "Faz 2 — Sunucu"
label "faz-3"     "bf3989" "Faz 3 — WAN"
label "faz-4"     "fb8500" "Faz 4 — Masaüstü"
label "faz-5"     "2da44e" "Faz 5 — Mobil"
label "guvenlik"  "d1242f" "Güvenlikle ilgili"
label "test"      "0e8a16" "Test, benchmark, fuzzing"
label "dokuman"   "6e7781" "Doküman"
label "karar"     "fbca04" "Verilmesi gereken tasarım kararı"

# ---------------------------------------------------------------- milestone'lar
# (macOS'un bash 3.2'si ilişkisel dizi desteklemediği için fonksiyon)
ms() {
  case "$1" in
    1) echo "Faz 1 — Çekirdek ve LAN" ;;
    2) echo "Faz 2 — Sunucu" ;;
    3) echo "Faz 3 — WAN" ;;
    4) echo "Faz 4 — Masaüstü" ;;
    5) echo "Faz 5 — Mobil" ;;
  esac
}
echo "• Milestone'lar"
existing_ms=$(gh api "repos/$REPO/milestones?state=all&per_page=100" --jq '.[].title')
for k in 1 2 3 4 5; do
  if ! grep -qxF "$(ms "$k")" <<<"$existing_ms"; then
    gh api "repos/$REPO/milestones" -f title="$(ms "$k")" >/dev/null
  fi
done

# ---------------------------------------------------------------- pano
echo "• Pano"
PROJECT_NUM=$(gh project list --owner "$OWNER" --limit 100 --format json \
  | jq -r --arg t "$PROJECT_TITLE" '.projects[] | select(.title == $t) | .number' | head -1)
if [[ -z "$PROJECT_NUM" ]]; then
  PROJECT_NUM=$(gh project create --owner "$OWNER" --title "$PROJECT_TITLE" --format json | jq -r .number)
  gh project link "$PROJECT_NUM" --owner "$OWNER" --repo "$REPO" >/dev/null || true
fi
PROJECT_ID=$(gh project view "$PROJECT_NUM" --owner "$OWNER" --format json | jq -r .id)
FIELDS=$(gh project field-list "$PROJECT_NUM" --owner "$OWNER" --format json)
STATUS_FIELD=$(jq -r '.fields[] | select(.name == "Status") | .id' <<<"$FIELDS")
opt() { jq -r --arg n "$1" '.fields[] | select(.name == "Status") | .options[] | select(.name == $n) | .id' <<<"$FIELDS"; }
OPT_TODO=$(opt "Todo"); OPT_PROGRESS=$(opt "In Progress"); OPT_DONE=$(opt "Done")

existing_issues=$(gh issue list --repo "$REPO" --state all --limit 500 --json title,url)

# ---------------------------------------------------------------- görevler
# durum | faz | etiketler | başlık | açıklama
TASKS=''
read -r -d '' TASKS <<'EOF' || true
done|1|faz-1,dokuman|Protokol v2 tasarım dokümanı|Tehdit modeli, şifreleme, WAN, hopping, AUTO, acil durum. `docs/protocol-v2.md`
done|1|faz-1|Rust workspace iskeleti ve CI|hop-core, hop-net, hop-cli, hop-server; GitHub Actions: fmt, clippy, test.
done|1|faz-1|Port / rol / protokol çizelgesi (§10.1)|`hop-core/src/schedule.rs`; Python ile bağımsız test vektörleri.
done|1|faz-1,guvenlik|Cihaz kimliği, DeviceCert, PeerId (§4.1)|Ed25519 + X25519, imzalı sertifika. `hop-core/src/identity.rs`
done|1|faz-1,guvenlik|Noise IK/XX el sıkışması ve SAS (§6.2)|Hello payload'ı, kimlik kontrolleri, şifreli sinyal kanalı. `hop-core/src/handshake.rs`
done|1|faz-1,guvenlik|Oturum sırrı ve adım anahtar zinciri (§6.3)|İleri giden zincir, adım başı anahtarlar, zeroize. `hop-core/src/keys.rs`
done|1|faz-1|Oturum parametreleri ve simetrik müzakere (§6.5)|`hop-core/src/config.rs`
done|1|faz-1,guvenlik|Paket formatı, ChaCha20-Poly1305, replay penceresi (§8)|`hop-core/src/packet.rs`, `frame.rs`; Python cryptography vektörü.
done|1|faz-1|Güvenilir mesaj kanalı — ARQ (§9)|RTO, parçalama, sıralı teslim, kümülatif ACK. `hop-core/src/arq.rs`
done|1|faz-1|Oturum durum makinesi ve make-before-break hopping (UDP)|`hop-core/src/session.rs`
done|1|faz-1|LAN el sıkışması, tokio sürücüsü ve hop CLI (§6.4)|`hop init/id/add/listen/connect`; localhost uçtan uca test.
progress|1|faz-1,test|Mac ↔ Linux gerçek LAN testi|**Bitti sayılması için:** iki makine en az 5 hop boyunca iki yönlü mesajlaşır; firewall notları README'ye eklenir.
todo|1|faz-1|Kontrol kanalı mesajları: HOP_ANNOUNCE, PATH_STATS, CONFIG_*, EMERGENCY|Spec §8.2 kanal 0, §10.2. Kodlama/çözme + testler.
todo|1|faz-1|TCP taşıma (doğrudan yol) (§11.1)|`--mode tcp` LAN'da hop'lar boyunca çalışır.
todo|1|faz-1|AUTO kararı: adım lideri duyurur (§11)|İki taraf her adımda aynı protokolü seçer; hata durumunda ikisi de UDP. Ayrışma testi.
todo|1|faz-1,guvenlik|Acil durum geçişi — LAN (§12)|Pasif acil port; bir port engellendiğinde oturum kendini kurtarır.
todo|1|faz-1|Çalışırken config değişikliği /mode, /set port-range (§13)|Öneri/kabul + config_id ile ayrışma koruması.
todo|1|faz-1|PING/PONG ile sürekli saat düzeltmesi (§7)|Uzun oturumda saat kayması toleransı aşmaz.
todo|1|faz-1,guvenlik|hop pair: XX + SAS ile eşleştirme (§4.2)|Kimlik metni elle kopyalanmadan eşleşme.
todo|1|faz-1,guvenlik|Oturum süresi dolunca yeniden el sıkışma (§6.3)|1 saat / 2^20 adım sonra kesintisiz yeni oturum.
todo|1|faz-1,test|Benchmark: v1 Python ↔ v2 Rust (§18)|Hop süresi, gecikme, teslim oranı karşılaştırma tablosu.
todo|1|faz-1,test,guvenlik|Fuzzing: paket, frame, hello ayrıştırıcıları (§18)|cargo-fuzz hedefleri.
todo|1|faz-1,guvenlik|Kimliği OS anahtar zincirinde saklama (§16)|macOS Keychain / Linux Secret Service.
todo|2|faz-2|Rendezvous sunucusu (§6.1)|axum + WSS, Ed25519 challenge ile kimlik doğrulama, blob iletimi, oran sınırı.
todo|2|faz-2|coturn kurulumu|docker-compose, TURN REST kimlik bilgileri, TLS.
todo|2|faz-2,guvenlik|QR kod ile eşleştirme (§4.2)|`hop2://pair?...` QR üretme/okuma.
todo|3|faz-3|STUN istemcisi ve NAT tipi tespiti (§10.4)|coturn 3478/3479 ile eşleme davranışı testi.
todo|3|faz-3|Hole punching: adaylar, PROBE, öncelikler (§10.2–10.3)|HOP_ANNOUNCE ile her adımda yeni yol; peer-reflexive.
todo|3|faz-3|TURN relay ve relay modunda hopping (§10.5)|Adım başı yeni allocation.
todo|3|faz-3,guvenlik|Acil durumun sinyal kanalı üzerinden koordinasyonu (§12)|EMERGENCY mesajı rendezvous üzerinden.
todo|3|faz-3,test|NAT simülasyon matrisi (§18)|Linux netns + iptables + tc netem; cone/simetrik kombinasyonları.
todo|3|faz-3,test|Gerçek WAN testi: ev Wi-Fi ↔ mobil hotspot|
todo|4|faz-4|Tauri 2 masaüstü uygulaması (§15)|v1 HTML/JS arayüzünün yeniden kullanımı; HTTP sunucusu yok, IPC.
todo|5|faz-5|Android uygulaması (§16)|Foreground service, ağ değişimi, pil ayarları.
todo|5|faz-5|iOS uygulaması (§16)|Arka plan davranışı, Keychain, local network izni.
todo|1|karar|Açık kararlar K1–K6 (§17)|TCP'nin kalması, QUIC, adım başı STUN, kişi listesi, sunucu alan adı, lisans.
EOF

echo "• Issue'lar"
while IFS='|' read -r status phase labels title body; do
  [[ -z "$title" ]] && continue
  url=$(jq -r --arg t "$title" '.[] | select(.title == $t) | .url' <<<"$existing_issues" | head -1)
  if [[ -z "$url" ]]; then
    url=$(gh issue create --repo "$REPO" --title "$title" \
      --body "${body:-—}"$'\n\n'"Ayrıntı: docs/ROADMAP.md, docs/protocol-v2.md" \
      --label "$labels" --milestone "$(ms "$phase")")
    echo "  + $title"
  else
    echo "  = $title"
  fi

  item=$(gh project item-add "$PROJECT_NUM" --owner "$OWNER" --url "$url" --format json | jq -r .id)
  case "$status" in
    done)     option="$OPT_DONE" ;;
    progress) option="$OPT_PROGRESS" ;;
    *)        option="$OPT_TODO" ;;
  esac
  gh project item-edit --id "$item" --project-id "$PROJECT_ID" \
    --field-id "$STATUS_FIELD" --single-select-option-id "$option" >/dev/null

  if [[ "$status" == "done" ]]; then
    state=$(gh issue view "$url" --json state --jq .state)
    [[ "$state" == "OPEN" ]] && gh issue close "$url" --reason completed >/dev/null
  fi
done <<<"$TASKS"

echo
echo "Pano hazır: https://github.com/users/$OWNER/projects/$PROJECT_NUM"
