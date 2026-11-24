#!/usr/bin/env bash
# Gerçek NAT matrisi (Faz 3.9, #31): Linux network namespace + iptables + tc netem.
#
#   sudo tests/netns/nat-matrix.sh target/release [senaryo...]
#
# Topoloji (her senaryo için sıfırdan):
#
#   [a] 10.0.1.2 ── [ra] NAT ──┐                       ┌── [rb] NAT ── [b] 10.0.2.2
#                  203.0.113.21 ├── br0 (ns "inet") ────┤ 203.0.113.22
#                               └── [srv] 203.0.113.10 ┘
#                                    hop-server :443 (+ STUN :3480), coturn :3478
#
# NAT türleri (ra/rb):
#   open  NAT yok, host doğrudan genel IP'de
#   home  MASQUERADE (Linux: port korur, eşleme uçtan bağımsız, filtre IP:port'a bağlı)
#   sym   MASQUERADE --random-fully (her hedefe yeni rastgele port: simetrik)
# Her bacakta 20 ms tek yön gecikme (netem).
#
# Her senaryoda B `hop online` ile bekler, A `hop connect` ile bağlanıp mesaj yollar.
# Sonuç: kurulan yol (doğrudan/relay), B'ye varan mesaj sayısı. Beklenenden sapma → çıkış 1.
set -euo pipefail

BIN=${1:?ikili klasörü (ör. target/release)}
shift
BIN=$(cd "$BIN" && pwd)
WORK=$(mktemp -d /tmp/hop-netns.XXXXXX)
MSGS=8
SRV_IP=203.0.113.10
LOG() { echo "[$(date +%T)] $*"; }

nsx() { local ns=$1; shift; ip netns exec "$ns" "$@"; }

cleanup() {
  for ns in a b ra rb srv inet; do
    ip netns pids "$ns" 2>/dev/null | xargs -r kill 2>/dev/null || true
    ip netns del "$ns" 2>/dev/null || true
  done
}

# veth: $1 ad (inet tarafı), $2 karşı ns, $3 karşı arayüz adı, $4 adres/maske
# Arayüzler kök ns'de çakışmasın diye geçici adla açılıp hedef ns'de yeniden adlandırılır
# (runner'da eth0 zaten var).
link_to_inet() {
  ip link add "$1" type veth peer name "t$1"
  ip link set "$1" netns inet
  ip link set "t$1" netns "$2"
  nsx "$2" ip link set "t$1" name "$3"
  nsx inet ip link set "$1" master br0 up
  nsx inet tc qdisc add dev "$1" root netem delay 20ms
  nsx "$2" ip addr add "$4" dev "$3"
  nsx "$2" ip link set "$3" up
}

# Bir taraf: $1 host ns (a/b), $2 router ns, $3 tür, $4 genel IP, $5 iç ağ (1/2)
side() {
  local host=$1 router=$2 kind=$3 pub=$4 n=$5
  ip netns add "$host"
  nsx "$host" ip link set lo up
  if [ "$kind" = open ]; then
    link_to_inet "v$host" "$host" eth0 "$pub/24"
    nsx "$host" ip route add default via 203.0.113.1 2>/dev/null || nsx "$host" ip route add default dev eth0
    return
  fi
  ip netns add "$router"
  nsx "$router" ip link set lo up
  nsx "$router" sysctl -qw net.ipv4.ip_forward=1
  link_to_inet "v$router" "$router" wan "$pub/24"
  nsx "$router" ip route add default dev wan
  ip link add "l$n" type veth peer name "h$n"
  ip link set "l$n" netns "$router"
  ip link set "h$n" netns "$host"
  nsx "$router" ip link set "l$n" name lan
  nsx "$host" ip link set "h$n" name eth0
  nsx "$router" ip addr add "10.0.$n.1/24" dev lan
  nsx "$router" ip link set lan up
  nsx "$host" ip addr add "10.0.$n.2/24" dev eth0
  nsx "$host" ip link set eth0 up
  nsx "$host" ip route add default via "10.0.$n.1"
  nat_rule "$router" "$kind"
}

nat_rule() {
  local router=$1 kind=$2
  nsx "$router" iptables -t nat -F POSTROUTING
  case $kind in
    home) nsx "$router" iptables -t nat -A POSTROUTING -o wan -j MASQUERADE ;;
    sym)  nsx "$router" iptables -t nat -A POSTROUTING -o wan -j MASQUERADE --random-fully ;;
    *) echo "bilinmeyen NAT türü $kind"; exit 2 ;;
  esac
}

topology() {
  cleanup
  ip netns add inet
  nsx inet ip link set lo up
  nsx inet ip link add br0 type bridge
  nsx inet ip link set br0 up
  # Açık hostların varsayılan rotası için köprüde bir adres.
  nsx inet ip addr add 203.0.113.1/24 dev br0
  ip netns add srv
  nsx srv ip link set lo up
  link_to_inet vsrv srv eth0 "$SRV_IP/24"
  side a ra "$1" 203.0.113.21 1
  side b rb "$2" 203.0.113.22 2
}

start_server() {
  local d=$WORK/srv
  mkdir -p "$d"
  "$BIN/hop-server" init --dir "$d" > /dev/null
  PIN=$("$BIN/hop-server" fingerprint --dir "$d" | grep -o 'sha256:[0-9a-f]*')
  local secret
  secret=$("$BIN/hop-server" turn-secret --dir "$d" | tail -1)
  cat > "$WORK/turnserver.conf" <<CONF
listening-port=3478
listening-ip=$SRV_IP
relay-ip=$SRV_IP
min-port=49160
max-port=49200
use-auth-secret
static-auth-secret=$secret
realm=hop
fingerprint
no-tls
no-dtls
no-cli
no-tcp-relay
user-quota=4
pidfile=$WORK/turnserver.pid
log-file=$WORK/turnserver.log
simple-log
CONF
  nsx srv turnserver -c "$WORK/turnserver.conf" > /dev/null 2>&1 &
  nsx srv env RUST_LOG=warn "$BIN/hop-server" run --dir "$d" --listen "$SRV_IP:443" \
    --open-registration --turn-url "turn:$SRV_IP:3478?transport=udp" \
    --stun-listen "$SRV_IP:3480" --stun-addr "$SRV_IP:3478,$SRV_IP:3480" \
    > "$WORK/server.log" 2>&1 &
  for _ in $(seq 50); do
    nsx srv bash -c "exec 3<>/dev/tcp/$SRV_IP/443" 2>/dev/null && return
    sleep 0.1
  done
  echo "sunucu açılmadı"; cat "$WORK/server.log"; exit 1
}

client() { # $1 ns, $2 ad, sonra hop argümanları
  local ns=$1 name=$2; shift 2
  nsx "$ns" "$BIN/hop" --home "$WORK/$name" "$@"
}

accounts() {
  client a alice init --key-store file > /dev/null
  client b bob init --key-store file > /dev/null
  client a alice server set "$SRV_IP:443" --pin "$PIN" > /dev/null
  client b bob server set "$SRV_IP:443" --pin "$PIN" > /dev/null
  client a alice register alice > /dev/null
  client b bob register bob > /dev/null
  client a alice request bob > /dev/null
  client b bob accept alice > /dev/null
}

# $1 ad, $2 A türü, $3 B türü, $4 beklenen yol (direct|relay|any), $5 isteğe bağlı: ağ değişimi
run_case() {
  local name=$1 ka=$2 kb=$3 want=$4 change=${5:-}
  LOG "── $name (A: $ka, B: $kb)"
  rm -rf "$WORK"; mkdir -p "$WORK"
  topology "$ka" "$kb"
  start_server
  accounts
  : > "$WORK/b.in"
  nsx b bash -c "tail -f $WORK/b.in | RUST_LOG=hop_net=info '$BIN/hop' --home '$WORK/bob' online --interval 3" \
    > "$WORK/b.log" 2>&1 &
  sleep 2
  (
    sleep 5
    for i in $(seq "$MSGS"); do
      echo "m$i"
      if [ -n "$change" ] && [ "$i" = 3 ]; then
        # Ağ değişimi: A'nın NAT'ı simetriğe döner, eski eşlemeler silinir.
        nat_rule ra sym
        nsx ra conntrack -F > /dev/null 2>&1 || true
        LOG "   A'nın ağı değişti (simetrik, eşlemeler silindi)"
      fi
      sleep 3
    done
    sleep 12
    echo /quit
    sleep 2
  ) | nsx a env RUST_LOG=hop_net=info,hop=info "$BIN/hop" --home "$WORK/alice" connect bob --interval 3 \
      > "$WORK/a.log" 2>&1 || true
  sleep 1
  local got path later
  got=$(grep -c '\[alice\] m' "$WORK/b.log" || true)
  # Kurulumda relay (3.7) ya da oturum ortasında relay'e yükselme (3.8).
  if grep -q 'doğrudan yol bulunamadı: relay üzerinden' "$WORK/a.log"; then path=relay; else path=direct; fi
  if grep -q 'relay üzerinden devam' "$WORK/a.log"; then later=relay; else later=-; fi
  local final=$path
  [ "$later" = relay ] && final=relay
  local verdict=ok
  [ "$got" -ge "$MSGS" ] || verdict=FAIL
  if [ "$want" != any ] && [ "$want" != "$final" ]; then verdict=FAIL; fi
  RESULTS+=("$(printf '%-28s %-5s kurulum=%-6s sonradan=%-5s mesaj=%s/%s' "$name" "$verdict" "$path" "$later" "$got" "$MSGS")")
  if [ "$verdict" != ok ]; then
    FAILED=1
    echo "---- A ($name)"; sed 's/\x1b\[[0-9;]*m//g' "$WORK/a.log" | tail -40
    echo "---- B ($name)"; sed 's/\x1b\[[0-9;]*m//g' "$WORK/b.log" | tail -25
    echo "---- coturn"; tail -15 "$WORK/turnserver.log" 2>/dev/null || true
  fi
  cleanup
}

trap cleanup EXIT
RESULTS=()
FAILED=0
CASES=("$@")
[ ${#CASES[@]} -gt 0 ] || CASES=(open-home home-home home-sym sym-sym change)
for c in "${CASES[@]}"; do
  case $c in
    open-home) run_case "açık ↔ ev" open home direct ;;
    home-home) run_case "ev ↔ ev" home home direct ;;
    # Linux MASQUERADE filtrelemesi IP:port'a bağlı: simetrik karşının gerçek portu
    # bilinemediği için doğrudan yol açılmaz (ICE'de de relay).
    home-sym)  run_case "ev ↔ simetrik" home sym relay ;;
    sym-sym)   run_case "simetrik ↔ simetrik" sym sym relay ;;
    change)    run_case "ev ↔ ev, A simetriğe geçer" home home relay change ;;
    *) echo "bilinmeyen senaryo $c"; exit 2 ;;
  esac
done
echo
echo "════ NAT matrisi ════"
printf '%s\n' "${RESULTS[@]}"
exit $FAILED
