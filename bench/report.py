#!/usr/bin/env python3
"""bench/results/*.json → Markdown tablo (stdout) + docs/benchmark-rtt.svg.

Kullanım: python3 bench/report.py
"""
import json
import math
import os
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
RES = os.path.join(ROOT, "bench", "results")


def load(name):
    with open(os.path.join(RES, name + ".json")) as f:
        r = json.load(f)
    with open(os.path.join(RES, name + ".res.json")) as f:
        r.update(json.load(f))
    return r


def fmt(v, digits=1):
    if v is None:
        return "—"
    return f"{v:.{digits}f}"


def ms(v):
    """Süre: < 1 sn ise ms, değilse sn (ondalık ayırıcı nokta)."""
    if v is None:
        return "—"
    if v >= 1000:
        return f"{v / 1000:.1f} sn"
    if v >= 100:
        return f"{v:.0f} ms"
    return f"{v:.2f} ms"


def table():
    rows = []
    for rate in (10, 50, 200):
        for mode in ("udp", "tcp"):
            for impl in ("v1", "v2"):
                name = f"{impl}-{mode}-{rate}"
                if not os.path.exists(os.path.join(RES, name + ".json")):
                    continue
                r = load(name)
                rows.append((rate, mode.upper(), impl, r))
    out = [
        "| Hız | Mod | Sürüm | Teslim | RTT p50 | RTT p95 | RTT p99 | RTT max | En uzun boşluk | CPU | Bellek |",
        "|---:|---|---|---:|---:|---:|---:|---:|---:|---:|---:|",
    ]
    for rate, mode, impl, r in rows:
        rt = r["rtt_ms"]
        label = "**v2 Rust**" if impl == "v2" else "v1 Python"
        out.append(
            f"| {rate}/sn | {mode} | {label} | %{fmt(r['delivery_pct'])} ({r['echoed']}/{r['sent']}) "
            f"| {ms(rt['p50'])} | {ms(rt['p95'])} | {ms(rt['p99'])} "
            f"| {ms(rt['max'])} | {ms(r['max_gap_ms'])} | {r['cpu_s']:.2f} sn "
            f"| {r['max_rss_mb']:.1f} MB |"
        )
    return "\n".join(out), rows


def svg(rows):
    """RTT p50 (log ölçek) çubuk grafiği; açık/koyu temada okunur renkler."""
    groups = [(rate, mode) for rate in (10, 50, 200) for mode in ("UDP", "TCP")]
    data = {(r, m, i): row["rtt_ms"]["p50"] for r, m, i, row in rows}
    w, h = 760, 360
    left, right, top, bottom = 70, 20, 50, 70
    pw, ph = w - left - right, h - top - bottom
    lo, hi = 0.1, 10000.0

    def y(v):
        v = max(lo, min(hi, v))
        return top + ph - (math.log10(v) - math.log10(lo)) / (math.log10(hi) - math.log10(lo)) * ph

    gw = pw / len(groups)
    bw = gw * 0.32
    parts = [
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {w} {h}" font-family="system-ui, sans-serif" font-size="12">',
        '<rect width="100%" height="100%" fill="#ffffff"/>',
        f'<text x="{w/2}" y="24" text-anchor="middle" font-size="15" font-weight="600" fill="#1f2328">'
        'Gidiş-dönüş süresi, ortanca (ms, log ölçek) — düşük daha iyi</text>',
    ]
    for v in (0.1, 1, 10, 100, 1000, 10000):
        yy = y(v)
        parts.append(f'<line x1="{left}" x2="{w-right}" y1="{yy:.1f}" y2="{yy:.1f}" stroke="#d0d7de" stroke-width="1"/>')
        label = f"{v:g}"
        parts.append(f'<text x="{left-8}" y="{yy+4:.1f}" text-anchor="end" fill="#57606a">{label}</text>')
    colors = {"v1": "#cf6a32", "v2": "#2f6fdb"}
    for gi, (rate, mode) in enumerate(groups):
        gx = left + gi * gw
        for k, impl in enumerate(("v1", "v2")):
            v = data.get((rate, mode, impl))
            if v is None:
                continue
            x = gx + gw * 0.15 + k * (bw + gw * 0.06)
            yy = y(v)
            parts.append(f'<rect x="{x:.1f}" y="{yy:.1f}" width="{bw:.1f}" height="{top+ph-yy:.1f}" fill="{colors[impl]}" rx="2"/>')
            txt = f"{v:.0f}" if v >= 10 else f"{v:.2f}"
            parts.append(f'<text x="{x+bw/2:.1f}" y="{yy-5:.1f}" text-anchor="middle" fill="#1f2328" font-size="11">{txt}</text>')
        parts.append(f'<text x="{gx+gw/2:.1f}" y="{top+ph+18}" text-anchor="middle" fill="#1f2328">{mode}</text>')
        parts.append(f'<text x="{gx+gw/2:.1f}" y="{top+ph+34}" text-anchor="middle" fill="#57606a">{rate} mesaj/sn</text>')
    lx = left + 10
    for k, (impl, name) in enumerate((("v1", "v1 Python"), ("v2", "v2 Rust"))):
        parts.append(f'<rect x="{lx + k*120}" y="{h-22}" width="12" height="12" fill="{colors[impl]}" rx="2"/>')
        parts.append(f'<text x="{lx + k*120 + 18}" y="{h-12}" fill="#1f2328">{name}</text>')
    parts.append("</svg>")
    path = os.path.join(ROOT, "docs", "benchmark-rtt.svg")
    with open(path, "w") as f:
        f.write("\n".join(parts) + "\n")
    return path


if __name__ == "__main__":
    md, rows = table()
    print(md)
    print(f"\n(grafik: {svg(rows)})", file=sys.stderr)
