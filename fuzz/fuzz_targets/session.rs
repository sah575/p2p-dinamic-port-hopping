//! Oturum durum makinesi: karşı tarafın anahtarlarıyla **geçerli şekilde şifrelenmiş** ama
//! içeriği keyfi frame'ler (ve dolayısıyla keyfi kontrol mesajları) taşıyan paketler,
//! zaman ilerlemesiyle karışık. Doğrulamayı geçen bir saldırganın / hatalı karşı tarafın
//! ulaşabileceği tüm yolları zorlar; panik olmamalı.
#![no_main]
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use arbitrary::Arbitrary;
use hop_core::config::{Mode, SessionParams};
use hop_core::frame::decode_frames;
use hop_core::keys::{KeyChain, SessionSecret};
use hop_core::packet::Sealer;
use hop_core::schedule::PeerIndex;
use hop_core::session::{Output, PathId, Session};
use libfuzzer_sys::fuzz_target;

#[derive(Arbitrary, Debug)]
enum Op {
    /// Karşı taraf (A) olarak `step` adımının anahtarlarıyla şifrelenmiş frame'ler.
    Sealed { step: u8, emergency: bool, plaintext: Vec<u8> },
    /// Ham (çoğunlukla geçersiz) paket.
    Raw { step: u8, data: Vec<u8> },
    Tick { dt: u16 },
    Send { len: u16 },
    Bind,
}

const SECRET: [u8; 32] = [42; 32];

fuzz_target!(|input: (bool, Vec<Op>)| {
    let (auto, ops) = input;
    let params = SessionParams {
        interval_ms: 2_000,
        heartbeat_ms: 500,
        start_delay_ms: 500,
        mode: if auto { Mode::Auto } else { Mode::Udp },
        ..SessionParams::desktop()
    };
    let peer = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
    let from = SocketAddr::new(peer, 20_000);
    let mut s = Session::new(&SessionSecret::from_bytes(SECRET), PeerIndex::B, params, peer, 500, 0);
    s.set_tcp_allowed(auto);
    let mut now = 0u64;
    let mut sealers: Vec<(u64, Sealer)> = Vec::new();
    let mut pending_binds: Vec<(PathId, u16)> = Vec::new();

    for op in ops.into_iter().take(256) {
        match op {
            Op::Sealed { step, emergency, plaintext } => {
                let step = u64::from(step % 64);
                let Ok(frames) = decode_frames(&plaintext) else { continue };
                if !sealers.iter().any(|(st, _)| *st == step) {
                    let mut chain = KeyChain::new(&SessionSecret::from_bytes(SECRET));
                    if chain.advance_to(step).is_err() {
                        continue;
                    }
                    sealers.push((step, Sealer::new(&chain.keys(), PeerIndex::A)));
                }
                let sealer = &mut sealers.iter_mut().find(|(st, _)| *st == step).unwrap().1;
                let Ok(pkt) = sealer.seal(&frames) else { continue };
                let path = if emergency { PathId::emergency(step, 1) } else { PathId::main(step) };
                s.handle_packet(path, from, &pkt, now);
            }
            Op::Raw { step, data } => {
                s.handle_packet(PathId::main(u64::from(step % 64)), from, &data, now);
            }
            Op::Tick { dt } => {
                now += u64::from(dt);
                s.handle_timeout(now);
            }
            Op::Send { len } => {
                let _ = s.send_message(1, &vec![0u8; usize::from(len) % 4096], now);
            }
            Op::Bind => {
                for (p, port) in pending_binds.drain(..) {
                    s.on_bound(p, port);
                }
            }
        }
        while let Some(out) = s.poll_output() {
            if let Output::Bind { path, candidates, .. } = out {
                pending_binds.push((path, candidates[0]));
            }
        }
        if let Some(t) = s.poll_timeout() {
            // Zamanlayıcı makul olmalı (geçmişte kalıp boş döngüye sokmamalı).
            assert!(t + 60_000 >= now || s.is_closed());
        }
        if s.is_closed() {
            break;
        }
    }
});
