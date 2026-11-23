# P2P Dinamik Port Hopping — v2 (Rust)

İki cihaz arasında uçtan uca şifreli mesajlaşma. Kullanılan port, zaman adımlarına göre
dışarıdan tahmin edilemeyecek şekilde sürekli değişir (Moving Target Defense).
LAN'da ve WAN'da (NAT arkası, mobil veri) çalışması hedeflenir.

Tasarım: [docs/protocol-v2.md](docs/protocol-v2.md)

## Yapı

| Crate | Görevi |
|---|---|
| `crates/hop-core` | I/O içermeyen protokol çekirdeği: port çizelgesi, anahtarlar, paket formatı, ARQ, durum makinesi |
| `crates/hop-net` | Ağ katmanı: UDP/TCP, STUN, hole punching, TURN relay, sinyal istemcisi |
| `crates/hop-cli` | Masaüstü komut satırı istemcisi (`hop`) |
| `crates/hop-server` | Rendezvous / sinyal sunucusu |

## Kurulum

Rust araç zinciri (bir kez):

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

Derleme ve test:

```bash
cargo build
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --all
```

## Durum

- [x] Protokol v2 taslağı
- [x] Workspace iskeleti, port/rol/protokol çizelgesi (§10.1) + test vektörleri
- [x] Kimlik, anahtar çizelgesi ve Noise IK/XX el sıkışması (§4, §6)
- [x] Paket formatı, ChaCha20-Poly1305 şifreleme, replay penceresi, TCP çerçeveleme (§8)
- [x] Güvenilir mesaj kanalı: ARQ, RTO, parçalama, sıralı teslim (§9)
- [ ] LAN modunda uçtan uca çalışan CLI
- [ ] Rendezvous sunucusu + coturn
- [ ] WAN: STUN, hole punching, relay
- [ ] Masaüstü uygulaması (Tauri), Android, iOS
