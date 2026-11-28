//! Kotlin bağlamalarını üretir: `cargo run -p hop-ffi --features bindgen --bin uniffi-bindgen
//! -- generate --library <libhop_ffi> --language kotlin --out-dir <dizin>`.
fn main() {
    uniffi::uniffi_bindgen_main()
}
