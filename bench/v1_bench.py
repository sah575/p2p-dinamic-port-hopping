#!/usr/bin/env python3
"""v1 (Python) ölçüm betiği — docs/BENCHMARK.md'deki senaryo.

v1'in kendi CommController sınıfını aynı süreçte iki uç olarak çalıştırır (localhost),
RSA el sıkışmasını atlayıp ortak parametrelerle başlatır. A sabit hızla mesaj gönderir,
B gelen her mesajı aynen geri yollar; A gidiş-dönüş süresini ölçer.

Kullanım:
    python3 bench/v1_bench.py --v1-dir <v1 klasörü> --mode UDP --rate 10 --duration 60
Çıktı: tek satır JSON (stdout).
"""
import argparse
import json
import logging
import statistics
import sys
import threading
import time


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--v1-dir", required=True)
    ap.add_argument("--mode", choices=["UDP", "TCP"], default="UDP")
    ap.add_argument("--interval", type=int, default=2)
    ap.add_argument("--rate", type=float, default=10.0)
    ap.add_argument("--duration", type=float, default=60.0)
    ap.add_argument("--size", type=int, default=64)
    args = ap.parse_args()

    sys.path.insert(0, args.v1_dir)
    from core.comm_controller import CommController  # noqa: E402

    logger = logging.getLogger("bench-v1")
    logger.addHandler(logging.NullHandler())
    logger.propagate = False

    params = {
        "timing_interval": args.interval,
        "port_range_min": 20000,
        "port_range_max": 30000,
        "mode": args.mode,
        "bootstrap_input_count": 5,
        "start_delay": 1.0,
        "session_seed": "benchmark",
        "session_start_at": 0,
    }
    start = time.monotonic() + 1.0
    a = CommController("127.0.0.1", 0, dict(params), logger, mode=args.mode,
                       session_start_monotonic=start)
    b = CommController("127.0.0.1", 1, dict(params), logger, mode=args.mode,
                       session_start_monotonic=start)
    a.start()
    b.start()

    stop = threading.Event()
    sent_at = {}
    rtts = []
    arrivals = []

    def echo():
        while not stop.is_set():
            for m in b.fetch_messages():
                b.send_message(m)
            time.sleep(0.002)

    def collect():
        while not stop.is_set():
            for m in a.fetch_messages():
                now = time.monotonic()
                seq = int(m[:8])
                if seq in sent_at:
                    rtts.append((now - sent_at.pop(seq)) * 1000.0)
                    arrivals.append(now)
            time.sleep(0.002)

    threading.Thread(target=echo, daemon=True).start()
    threading.Thread(target=collect, daemon=True).start()

    time.sleep(max(0.0, start - time.monotonic()) + 0.5)
    t0 = time.monotonic()
    period = 1.0 / args.rate
    seq = 0
    while time.monotonic() - t0 < args.duration:
        text = f"{seq:08d}".ljust(args.size, "x")
        sent_at[seq] = time.monotonic()
        a.send_message(text)
        seq += 1
        next_t = t0 + seq * period
        time.sleep(max(0.0, next_t - time.monotonic()))
    time.sleep(5.0)  # kuyruktakilerin boşalması için
    stop.set()
    a.stop()
    b.stop()

    print(json.dumps(summary("v1-python", args.mode, args.rate, args.duration,
                             seq, rtts, arrivals)))


def summary(impl, mode, rate, duration, sent, rtts, arrivals):
    rtts = sorted(rtts)

    def pct(p):
        if not rtts:
            return None
        return round(rtts[min(len(rtts) - 1, int(p / 100.0 * len(rtts)))], 2)

    gaps = [(b - a) * 1000.0 for a, b in zip(arrivals, arrivals[1:])]
    return {
        "impl": impl,
        "mode": mode,
        "rate": rate,
        "duration_s": duration,
        "sent": sent,
        "echoed": len(rtts),
        "delivery_pct": round(100.0 * len(rtts) / sent, 2) if sent else 0,
        "rtt_ms": {"p50": pct(50), "p95": pct(95), "p99": pct(99),
                   "max": round(rtts[-1], 2) if rtts else None,
                   "mean": round(statistics.mean(rtts), 2) if rtts else None},
        "max_gap_ms": round(max(gaps), 1) if gaps else None,
    }


if __name__ == "__main__":
    main()
