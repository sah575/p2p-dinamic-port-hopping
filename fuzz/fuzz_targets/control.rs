//! Kontrol mesajları: panik yok; çözülen mesaj kodlanıp aynı mesaja çözülmeli.
#![no_main]
use hop_core::control::ControlMsg;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(m) = ControlMsg::decode(data) {
        let bytes = m.encode().expect("çözülen mesaj kodlanabilmeli");
        assert_eq!(ControlMsg::decode(&bytes).expect("yeniden çözülmeli"), m);
    }
});
