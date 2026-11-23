//! v2 ölçüm aracı — `docs/BENCHMARK.md`'deki senaryo (v1 için `bench/v1_bench.py`).
//!
//! Aynı süreçte iki uç (localhost), gerçek Noise el sıkışması, gerçek soketler ve tam
//! şifreleme. A sabit hızla mesaj gönderir, B gelen her mesajı aynen geri yollar; A
//! gidiş-dönüş süresini ölçer. Çıktı: tek satır JSON.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use clap::{Parser, ValueEnum};
use hop_core::config::{Mode, SessionParams};
use hop_core::handshake::{Capabilities, LocalHello};
use hop_core::identity::Identity;
use hop_core::session::Session;
use hop_net::driver::{self, Command, Event, SessionHandle};
use hop_net::lan::{self, LanListener};
use hop_net::MonoClock;

#[derive(Parser)]
struct Args {
    #[arg(long, value_enum, default_value_t = ModeArg::Udp)]
    mode: ModeArg,
    /// Port değiştirme aralığı (ms)
    #[arg(long, default_value_t = 2_000)]
    interval_ms: u32,
    /// Saniyedeki mesaj sayısı
    #[arg(long, default_value_t = 10.0)]
    rate: f64,
    /// Ölçüm süresi (sn)
    #[arg(long, default_value_t = 60.0)]
    duration: f64,
    /// Mesaj boyutu (bayt)
    #[arg(long, default_value_t = 64)]
    size: usize,
}

#[derive(Clone, Copy, ValueEnum)]
enum ModeArg {
    Udp,
    Tcp,
}

fn hello(mode: Mode, interval_ms: u32) -> LocalHello {
    LocalHello {
        params: SessionParams {
            interval_ms,
            mode,
            start_delay_ms: 1_000,
            ..SessionParams::desktop()
        },
        caps: Capabilities {
            ipv6: false,
            tcp_direct: true,
        },
    }
}

fn start(c: lan::Connected, clock: MonoClock) -> SessionHandle {
    let e = c.established;
    let mut s = Session::new(
        &e.secret,
        e.local_index,
        e.params,
        c.peer_ip,
        c.epoch_ms,
        clock.now_ms(),
    );
    s.set_tcp_allowed(e.remote_caps.tcp_direct);
    driver::spawn(s, c.peer_ip, clock)
}

fn percentile(sorted: &[f64], p: f64) -> Option<f64> {
    if sorted.is_empty() {
        return None;
    }
    let idx = ((p / 100.0) * sorted.len() as f64) as usize;
    Some(sorted[idx.min(sorted.len() - 1)])
}

fn json_num(v: Option<f64>) -> String {
    v.map_or("null".into(), |x| format!("{:.2}", x))
}

#[tokio::main]
async fn main() {
    let args = Args::parse();
    let (mode, mode_name) = match args.mode {
        ModeArg::Udp => (Mode::Udp, "UDP"),
        ModeArg::Tcp => (Mode::Tcp, "TCP"),
    };
    let clock = MonoClock::new();
    let alice = Identity::generate(1);
    let bob = Identity::generate(1);
    let bob_public = bob.public().clone();
    let listener = LanListener::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let known = vec![alice.public().clone()];
    let h = hello(mode, args.interval_ms);
    let bob_side = tokio::spawn(async move { listener.accept(&bob, &known, h, &clock).await });
    let a = lan::connect(addr, &alice, &bob_public, h, &clock)
        .await
        .expect("el sıkışma (A)");
    let b = bob_side.await.unwrap().expect("el sıkışma (B)");
    let epoch_ms = a.epoch_ms;
    let mut ha = start(a, clock);
    let mut hb = start(b, clock);

    // B: gelen her mesajı aynen geri gönder.
    let b_cmd = hb.commands.clone();
    let echo = tokio::spawn(async move {
        while let Some(ev) = hb.events.recv().await {
            if let Event::Message(m) = ev {
                let _ = b_cmd.send(Command::Send(m)).await;
            }
        }
    });

    // A: geri gelenleri topla.
    let (arr_tx, mut arr_rx) = tokio::sync::mpsc::unbounded_channel::<(u32, Instant)>();
    let collector = tokio::spawn(async move {
        while let Some(ev) = ha.events.recv().await {
            if let Event::Message(m) = ev {
                if m.len() >= 4 {
                    let seq = u32::from_be_bytes([m[0], m[1], m[2], m[3]]);
                    let _ = arr_tx.send((seq, Instant::now()));
                }
            }
        }
    });

    // Adım 0 başlayana kadar bekle (+0,5 sn, v1 betiğiyle aynı).
    let wait = epoch_ms.saturating_sub(clock.now_ms()) + 500;
    tokio::time::sleep(Duration::from_millis(wait)).await;

    let mut sent_at: HashMap<u32, Instant> = HashMap::new();
    let period = Duration::from_secs_f64(1.0 / args.rate);
    let t0 = Instant::now();
    let mut seq: u32 = 0;
    while t0.elapsed().as_secs_f64() < args.duration {
        let mut payload = vec![b'x'; args.size.max(4)];
        payload[..4].copy_from_slice(&seq.to_be_bytes());
        sent_at.insert(seq, Instant::now());
        ha.commands.send(Command::Send(payload)).await.unwrap();
        seq += 1;
        let next = t0 + period * seq;
        tokio::time::sleep_until(tokio::time::Instant::from_std(next)).await;
    }
    tokio::time::sleep(Duration::from_secs(5)).await; // kuyruğun boşalması için

    let mut rtts = Vec::new();
    let mut arrivals = Vec::new();
    while let Ok((s, at)) = arr_rx.try_recv() {
        if let Some(t) = sent_at.remove(&s) {
            rtts.push(at.duration_since(t).as_secs_f64() * 1000.0);
            arrivals.push(at);
        }
    }
    let _ = ha.commands.send(Command::Close).await;
    collector.abort();
    echo.abort();

    rtts.sort_by(|x, y| x.partial_cmp(y).unwrap());
    let mean = if rtts.is_empty() {
        None
    } else {
        Some(rtts.iter().sum::<f64>() / rtts.len() as f64)
    };
    let max_gap = arrivals
        .windows(2)
        .map(|w| w[1].duration_since(w[0]).as_secs_f64() * 1000.0)
        .fold(None, |m: Option<f64>, g| Some(m.map_or(g, |m| m.max(g))));
    let delivery = if seq == 0 {
        0.0
    } else {
        100.0 * rtts.len() as f64 / f64::from(seq)
    };
    println!(
        "{{\"impl\": \"v2-rust\", \"mode\": \"{mode_name}\", \"rate\": {}, \"duration_s\": {}, \
         \"sent\": {seq}, \"echoed\": {}, \"delivery_pct\": {:.2}, \"rtt_ms\": {{\"p50\": {}, \
         \"p95\": {}, \"p99\": {}, \"max\": {}, \"mean\": {}}}, \"max_gap_ms\": {}}}",
        args.rate,
        args.duration,
        rtts.len(),
        delivery,
        json_num(percentile(&rtts, 50.0)),
        json_num(percentile(&rtts, 95.0)),
        json_num(percentile(&rtts, 99.0)),
        json_num(rtts.last().copied()),
        json_num(mean),
        json_num(max_gap),
    );
}
