//! Uygulama mesajları (metin, yanıt, makbuz): panik yok; çözülen mesaj kodlanıp aynı mesaja
//! çözülmeli (eski `TEXT` de `TEXT2` olarak yeniden kodlanır).
#![no_main]
use hop_core::app::AppMsg;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(m) = AppMsg::decode(data) {
        assert_eq!(AppMsg::decode(&m.encode()).expect("yeniden çözülmeli"), m);
    }
});
