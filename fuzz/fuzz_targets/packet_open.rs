//! Şifreli paket açma: keyfi bayt dizisi asla panik yaratmamalı (§8.3: sessizce at).
#![no_main]
use hop_core::keys::{KeyChain, SessionSecret};
use hop_core::packet::{peek_header, Opener};
use hop_core::schedule::PeerIndex;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let keys = KeyChain::new(&SessionSecret::from_bytes([7; 32])).keys();
    let _ = peek_header(data);
    let mut o = Opener::new(&keys, PeerIndex::B);
    let _ = o.open(data);
    // Aynı paket ikinci kez: replay yolu da panik yaratmamalı.
    let _ = o.open(data);
});
