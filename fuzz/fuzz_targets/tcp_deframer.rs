//! TCP akışından paket ayıklama: keyfi parçalarla beslenen akış panik/sonsuz döngü yaratmamalı.
#![no_main]
use hop_core::packet::TcpDeframer;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|chunks: Vec<Vec<u8>>| {
    let mut d = TcpDeframer::default();
    for c in chunks {
        d.push(&c);
        let mut n = 0;
        loop {
            match d.next_packet() {
                Ok(Some(_)) => {
                    n += 1;
                    assert!(n < 100_000);
                }
                Ok(None) => break,
                Err(_) => return, // akış bozuk: bağlantı kapatılır
            }
        }
    }
});
