//! Frame ayrıştırıcı: panik yok; çözülen her liste yeniden kodlanıp aynı listeye çözülmeli.
#![no_main]
use hop_core::frame::{decode_frames, encode_frames};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(frames) = decode_frames(data) {
        let bytes = encode_frames(&frames).expect("çözülen frame'ler kodlanabilmeli");
        assert_eq!(decode_frames(&bytes).expect("yeniden çözülmeli"), frames);
    }
});
