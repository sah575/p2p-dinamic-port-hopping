//! TURN istemcisi: sunucudan gelen keyfi paket asla panik yaratmamalı (ChannelData, Data
//! göstergesi, cevaplar); ardından zamanlayıcılar da çalışmalı.
#![no_main]
use hop_core::turn::{parse_channel_data, TurnClient};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = parse_channel_data(data);
    let mut c = TurnClient::new("188.132.198.43:3478".parse().unwrap(), "u", "p");
    c.allocate(0);
    while c.poll_transmit().is_some() {}
    // Aynı veri birkaç kez, farklı anlarda.
    for now in [1u64, 600, 5_000] {
        let _ = c.handle_packet(data, now);
        c.handle_timeout(now);
        while c.poll_transmit().is_some() {}
        while c.poll_event().is_some() {}
    }
    let _ = c.poll_timeout();
});
