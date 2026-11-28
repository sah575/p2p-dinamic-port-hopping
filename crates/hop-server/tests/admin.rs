//! Yönetici komutları: `hop-server account list / delete` (süreç olarak çalıştırılır).

use std::path::Path;
use std::process::Command;

use hop_server::certs::ServerDir;
use hop_server::db::Db;

const BIN: &str = env!("CARGO_BIN_EXE_hop-server");

fn run(dir: &Path, args: &[&str]) -> (bool, String, String) {
    let out = Command::new(BIN)
        .args(args)
        .arg("--dir")
        .arg(dir)
        .env("RUST_LOG", "warn")
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn account_list_and_delete() {
    let dir = std::env::temp_dir().join(format!("hop-admin-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    {
        let db = Db::open(&ServerDir::new(&dir).db_path()).unwrap();
        for (p, n) in [
            ("PA", Some("t_alice")),
            ("PB", Some("t_bob")),
            ("PC", Some("tx_carol")),
            ("PD", Some("e2e_dave")),
            ("PE", None),
        ] {
            db.register(p, b"x", None, n, 86_400).unwrap().unwrap();
        }
        db.friend_request("PA", "PB", 2).unwrap().unwrap();
        db.respond("PB", "PA", true, 3).unwrap().unwrap();
    }

    let (ok, all, _) = run(&dir, &["account", "list"]);
    assert!(ok);
    assert_eq!(all.lines().count(), 5, "{all}");
    assert!(all.contains("@t_alice") && all.contains("PA") && all.contains("1970-01-02 00:00"));
    assert!(all.contains("(nickname yok)"), "{all}");
    let (_, t, err) = run(&dir, &["account", "list", "--prefix", "t_"]);
    assert_eq!(t.lines().count(), 2, "{t}");
    assert!(!t.contains("tx_carol"), "`_` joker değil: {t}");
    assert!(err.contains("2 hesap"), "{err}");

    // --yes olmadan yalnızca gösterir.
    let (ok, out, err) = run(&dir, &["account", "delete", "@t_alice", "PB"]);
    assert!(ok, "{err}");
    assert!(
        out.contains("silinecek: @t_alice PA  (1 arkadaşlık"),
        "{out}"
    );
    assert!(err.contains("Hiçbir şey silinmedi"), "{err}");
    assert_eq!(run(&dir, &["account", "list"]).1.lines().count(), 5);

    // Biri bulunamazsa hiçbiri silinmez.
    let (ok, _, err) = run(
        &dir,
        &["account", "delete", "t_alice", "yok_boyle", "--yes"],
    );
    assert!(!ok && err.contains("yok_boyle"), "{err}");
    assert_eq!(run(&dir, &["account", "list"]).1.lines().count(), 5);

    // Nickname (büyük harf, @) ve peer_id ile; aynı hesap iki kez verilirse bir kez.
    let (ok, out, err) = run(
        &dir,
        &["account", "delete", "@T_Alice", "PB", "t_bob", "--yes"],
    );
    assert!(ok, "{err}");
    assert_eq!(out.matches("silindi:").count(), 2, "{out}");
    assert!(err.contains("30 gün"), "{err}");
    let (_, left, _) = run(&dir, &["account", "list"]);
    assert_eq!(left.lines().count(), 3, "{left}");
    assert!(!left.contains("t_alice") && !left.contains("t_bob"));

    // Nickname bekletmede: başka bir hesap alamaz.
    let db = Db::open(&ServerDir::new(&dir).db_path()).unwrap();
    assert!(db.set_nickname("PC", "t_alice", 100).unwrap().is_err());
    std::fs::remove_dir_all(&dir).unwrap();
}
