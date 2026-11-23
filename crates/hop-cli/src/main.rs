//! `hop` — masaüstü komut satırı istemcisi (Python `main.py`'nin yerine geçecek).

fn main() {
    println!(
        "hop {} (protokol v{}) — henüz geliştirme aşamasında",
        env!("CARGO_PKG_VERSION"),
        hop_core::PROTOCOL_VERSION
    );
}
