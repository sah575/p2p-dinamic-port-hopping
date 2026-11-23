//! Kimlik çözme/doğrulama ve PeerId ayrıştırma.
#![no_main]
use hop_core::identity::{PeerId, PublicIdentity};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(id) = PublicIdentity::decode(data) {
        let _ = id.verify();
        let _ = id.peer_id().grouped();
        assert_eq!(PublicIdentity::decode(&id.encode()).unwrap(), id);
    }
    if let Ok(s) = std::str::from_utf8(data) {
        if let Ok(p) = s.parse::<PeerId>() {
            assert_eq!(p.grouped().parse::<PeerId>().unwrap(), p);
        }
    }
});
