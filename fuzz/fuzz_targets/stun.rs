//! STUN çözme: keyfi bayt dizisi asla panik yaratmamalı; çözülen mesaj yeniden kodlanıp
//! tekrar çözülebilmeli (öznitelikler korunur).
#![no_main]
use hop_core::stun::{is_stun, verify_integrity, Message};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = is_stun(data);
    let _ = verify_integrity(data, b"anahtar");
    if let Ok(m) = Message::decode(data) {
        let _ = m.mapped_address();
        let _ = m.error_code();
        let again = Message::decode(&m.encode(Some(b"k"), true)).expect("kendi kodladığımız çözülmeli");
        assert_eq!(again.attrs, m.attrs);
    }
});
