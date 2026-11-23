//! El sıkışma hello payload'ı (kimlik, sertifika, parametreler, zaman damgaları).
#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    hop_core::handshake::fuzz_hello(data);
});
