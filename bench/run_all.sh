#!/usr/bin/env bash
# v1 (Python) ve v2 (Rust) ölçüm matrisini çalıştırır; sonuçlar bench/results/ altına.
# Kullanım: bench/run_all.sh <v1 klasörü (core/ içeren)> [süre_sn]
# Not: v1 Python ≥ 3.10 ister; daha eskiyse timing_sync.py başına
#      `from __future__ import annotations` eklenmiş bir kopya verin.
set -euo pipefail
V1_DIR="$1"
DURATION="${2:-60}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
OUT="$ROOT/bench/results"
mkdir -p "$OUT"
cargo build --release -q -p hop-bench --manifest-path "$ROOT/Cargo.toml"
BENCH="$ROOT/target/release/hop-bench"

# /usr/bin/time çıktısından CPU (user+sys sn) ve en yüksek bellek (MB)
measure() {
  local name="$1"; shift
  local tfile; tfile="$(mktemp)"
  if [[ "$(uname)" == "Darwin" ]]; then
    /usr/bin/time -l "$@" > "$OUT/$name.json" 2> "$tfile"
    local rss_b user sys
    rss_b=$(awk '/maximum resident set size/ {print $1}' "$tfile")
    read -r _ _ user _ sys _ < <(grep -E ' real ' "$tfile")
    awk -v u="$user" -v s="$sys" -v r="$rss_b" 'BEGIN { printf "{\"cpu_s\": %.2f, \"max_rss_mb\": %.1f}\n", u + s, r / 1048576 }' > "$OUT/$name.res.json"
  else
    /usr/bin/time -f '%U %S %M' "$@" > "$OUT/$name.json" 2> "$tfile"
    read -r user sys rss_kb < <(tail -1 "$tfile")
    awk -v u="$user" -v s="$sys" -v r="$rss_kb" 'BEGIN { printf "{\"cpu_s\": %.2f, \"max_rss_mb\": %.1f}\n", u + s, r / 1024 }' > "$OUT/$name.res.json"
  fi
  rm -f "$tfile"
  echo "$name: $(cat "$OUT/$name.json") $(cat "$OUT/$name.res.json")"
}

for rate in 10 50 200; do
  for mode in UDP TCP; do
    lower=$(echo "$mode" | tr 'A-Z' 'a-z')
    measure "v1-$lower-$rate" python3 -I "$ROOT/bench/v1_bench.py" --v1-dir "$V1_DIR" --mode "$mode" --rate "$rate" --duration "$DURATION"
    measure "v2-$lower-$rate" "$BENCH" --mode "$lower" --rate "$rate" --duration "$DURATION"
  done
done
