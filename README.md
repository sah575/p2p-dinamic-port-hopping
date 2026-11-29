<p align="center"><img src="assets/icon/hop4z-macos-1024.png" width="128" alt="hop4z"></p>

# hop4z — P2P dynamic port hopping

**English** · [Türkçe](README.tr.md)

End-to-end encrypted messaging between two devices. The port in use keeps changing on a
time-step schedule that outsiders cannot predict (Moving Target Defense). Messages never pass
through or rest on the server; the server is only for discovery (username → key) and
connection setup. Works on LAN and WAN (behind NAT, on mobile data, via relay).

A graduation project at Çankaya University; a **research prototype**. Desktop (macOS, Linux),
Android, the command-line client and the server all share the same Rust core. The example
server accepts registrations by invitation only. The app's user interface is currently in
Turkish.

- End-to-end encryption: Noise IK/XX handshake, ChaCha20-Poly1305, seamless rekeying
- Port hopping: synchronized schedule, make-before-break switching, coordinated emergency port
- NAT traversal: STUN, hole punching, per-step probing depending on NAT type, TURN relay
- Messaging: ephemeral (self-deleting) messages, replies, local encrypted archive, P2P files and voice messages
- Android: background service, content-free wake-up via FCM, identity key in the Keystore

Design: [docs/protocol-v2.md](docs/protocol-v2.md) · Roadmap: [docs/ROADMAP.md](docs/ROADMAP.md) · Measurements (v1 ↔ v2): [docs/BENCHMARK.md](docs/BENCHMARK.md) · Fuzzing: [docs/FUZZING.md](docs/FUZZING.md) — the design and planning documents are in Turkish.

## Layout

| Path | Purpose |
|---|---|
| `crates/hop-core` | I/O-free protocol core: port schedule, keys, packet format, ARQ, state machine |
| `crates/hop-net` | Networking: UDP/TCP, STUN, hole punching, TURN relay, signaling client |
| `crates/hop-app` | UI-independent app core: contacts and trust, offline queue, sessions via the server, multi-session node (`Node`) |
| `crates/hop-cli` | Command-line client (`hop`), a thin shell over `hop-app` |
| `crates/hop-service` | UI commands and events (JSON contract shared by desktop and Android) |
| `crates/hop-ffi` | Android bindings (UniFFI → Kotlin) |
| `crates/hop-proto` | Client ↔ server protocol: JSON messages, TLS certificate pinning, WSS connection |
| `crates/hop-server` | Rendezvous / signaling server (`hop-server init / run / invite / fingerprint`) |
| `crates/hop-bench` | v1 ↔ v2 measurement tool (with the scripts in `bench/`) |
| `android/` | Android app (Kotlin + Jetpack Compose): [docs/ANDROID.md](docs/ANDROID.md) |
| `desktop/` | Desktop app (Tauri 2 + Svelte; separate workspace): [docs/DESKTOP.md](docs/DESKTOP.md) |
| `deploy/` | Server installation and hardening: [deploy/README.md](deploy/README.md) |

## Download

Prebuilt packages are on the [Releases](https://github.com/sah575/p2p-dinamic-port-hopping/releases)
page: the Android APK (signed; certificate SHA-256 in the release notes) and desktop packages
(`.dmg`, `.deb`, AppImage).

## Build

Rust toolchain (once):

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

Build and test:

```bash
cargo build
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --all
```

Android and desktop builds: see [docs/ANDROID.md](docs/ANDROID.md) and [docs/DESKTOP.md](docs/DESKTOP.md).

## Usage (LAN)

On both computers:

```bash
cargo build --release
./target/release/hop init        # create an identity (secret keys in Keychain / Secret Service)
```

**Pair** the devices (once). One side waits, the other gives its IP:

```bash
./target/release/hop pair
```

```bash
./target/release/hop pair 192.168.1.22
```

Both screens show the same 6-digit code. Compare the codes (by phone or in person); if they
match, confirm on both sides and name the contact. The contact is saved only when both sides
confirm. If the codes differ, someone may be in the middle; do not confirm.

Secret keys are stored in the operating system's keychain (macOS Keychain, Linux Secret
Service) by default, otherwise in `~/.hop/identity` (0600). `hop key-store` shows where they
are; `hop key-store keyring` / `hop key-store file` moves them.

One side listens, the other connects:

```bash
./target/release/hop listen
```

```bash
./target/release/hop connect ali 192.168.1.22
```

Required ports: **55000/tcp** (listening side, handshake) and **20000–32767/udp** (both
sides, hop ports). In the chat, `/status` shows the current port, step and network; `/help`
lists all commands.

## Server

```bash
cargo build --release -p hop-server
hop-server init --dir /var/lib/hop          # certificate + database; prints the fingerprint
hop-server run  --dir /var/lib/hop --listen 0.0.0.0:443
hop-server invite create --dir /var/lib/hop # single-use invitation code (72 hours)
hop-server account list  --dir /var/lib/hop
# TURN: run ... --turn-url 'turn:<ip>:3478?transport=udp'
# FCM wake-up: run ... --fcm-credentials /var/lib/hop/fcm.json
```

Clients connect to the server with a `sha256:…` fingerprint (no certificate authority).
`init` never overwrites an existing certificate; if the fingerprint changes, clients cannot
connect.

### Client via the server

```bash
hop server set <ip>:443 --pin sha256:…   # from the server administrator
hop register alice --invite ABCD-EFGH-IJKL-MNOP
hop find bob                  # PeerId + safety number
hop request bob               # bob: hop requests → hop accept alice
hop online                    # (bob) wait; accept connections from friends
hop connect bob               # (alice) direct encrypted session via the server
hop send bob "see you tonight" # queued (⏳) if bob is offline; delivered when online
hop account delete            # shows what will be deleted; --yes deletes the account and local profile
```

If no direct path can be found (e.g. both sides behind carrier-grade NAT), the server's TURN
relay is used; the content stays end-to-end encrypted.

## Status

| Phase | Scope | Status |
|---|---|---|
| 1 | Core protocol and LAN | ✅ |
| 2 | Server (rendezvous, friends, offline queue) | ✅ |
| 3 | WAN: STUN, hole punching, relay | ✅ |
| 4 | Desktop app | ✅ |
| 5 | Ephemeral messages, replies, archive, files, voice messages | ✅ |
| 6 | Android (hop4z, `android-v0.1.0`) | ✅ |
| 7 | Voice calls | Planned |

Details: [docs/ROADMAP.md](docs/ROADMAP.md).

## Security

Please report vulnerabilities privately rather than in a public issue: [SECURITY.md](SECURITY.md).

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT License ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion
in this work by you, as defined in the Apache-2.0 license, shall be dual licensed as above,
without any additional terms or conditions.
