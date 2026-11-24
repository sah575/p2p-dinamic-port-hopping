#!/usr/bin/env bash
# Tüm fuzz hedeflerini sırayla çalıştırır. Kullanım: fuzz/run_all.sh [hedef_başına_sn]
# Gerekli: rustup toolchain install nightly && cargo install cargo-fuzz
set -uo pipefail
cd "$(dirname "$0")"
SECS="${1:-60}"
status=0
for t in packet_open frames control hello identity tcp_deframer arq session stun turn; do
  dur="$SECS"; [[ "$t" == session ]] && dur=$((SECS * 3))
  out=$(cargo +nightly fuzz run -O "$t" -- -max_total_time="$dur" -print_final_stats=1 2>&1)
  if echo "$out" | grep -aqE "^==[0-9]+== ERROR|panicked|deadly signal|Test unit written"; then
    echo "✗ $t: HATA BULUNDU"; echo "$out" | grep -aE "panicked|ERROR|Test unit written|^thread" | head -8
    status=1
  else
    runs=$(echo "$out" | grep -aE "stat::number_of_executed_units" | awk '{print $2}')
    cov=$(echo "$out" | grep -aE "^#[0-9]+.*DONE" | grep -oE "cov: [0-9]+" | head -1)
    echo "✓ $t: ${dur} sn, ${runs:-?} çalıştırma, $cov"
  fi
done
exit $status
