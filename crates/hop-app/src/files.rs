//! P2P dosya aktarımı (Faz 5.5, `docs/FAZ5-PLAN.md` K17, §4).
//!
//! Dosya oturumun şifreli güvenilir kanalından parça parça gider; **sunucuda hiç durmaz**.
//! Akış: gönderen `FILE_OFFER` (ad, boyut, SHA-256) → alıcı kabul ederse `FILE_ACCEPT` →
//! gönderen `FILE_CHUNK`'ları sırayla yollar, alıcı her parçada `FILE_PROGRESS` ile
//! aldığını bildirir (son parçanınki özet doğrulandıktan sonra; akış denetimi: gönderen en çok [`WINDOW`] bayt önde gider; böylece
//! sohbet mesajları büyük bir dosyanın arkasında uzun beklemez; 1 MB ≈ 85 ms RTT ile 12 MB/sn) → `FILE_DONE` → alıcı
//! SHA-256'yı doğrular, `.part` dosyasını asıl adına taşır.
//!
//! Sınırlar: doğrudan yolda [`MAX_DIRECT`], relay yolunda [`MAX_RELAY`] (VDS bant
//! genişliği); yol aktarım sırasında relay'e düşerse büyük aktarım iptal edilir. Dosyalar
//! yalnızca iki taraf da çevrimiçiyken gider (çevrimdışı kuyruk yok).
//!
//! [`Transfers`] ağdan bağımsızdır: girdileri alır, gönderilecek baytları ve olayları
//! [`Action`] olarak biriktirir; oturum yürütücüsü ([`crate::chat`]) bunları uygular.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use hop_core::app::{AppMsg, CancelReason, FileId, FileKind, FileMsg, MAX_FILE_NAME};
use sha2::{Digest, Sha256};

use crate::chat::SessionEvent;
use crate::messages::new_id;

/// Doğrudan yolda en büyük dosya.
pub const MAX_DIRECT: u64 = 2 * 1024 * 1024 * 1024;
/// Relay (VDS) yolunda en büyük dosya.
pub const MAX_RELAY: u64 = 50 * 1024 * 1024;
/// Parça boyu.
pub const CHUNK: usize = 32 * 1024;
/// Gönderenin alıcının onayladığından en fazla bu kadar önde gitmesi.
pub const WINDOW: u64 = 32 * CHUNK as u64;
/// Aynı anda en çok bu kadar aktarım (her yönde).
pub const MAX_ACTIVE: usize = 4;

/// Gönderilmeye hazır dosya (özet önceden hesaplanır; büyük dosyada zaman alır).
#[derive(Debug, Clone)]
pub struct Prepared {
    pub fid: FileId,
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    pub sha256: [u8; 32],
    pub kind: FileKind,
    pub ttl_s: u32,
}

/// Dosyayı okuyup özetini çıkarır (engelleyici; `spawn_blocking` içinde çağrılır).
pub fn prepare(path: &Path, kind: FileKind, ttl_s: u32) -> Result<Prepared> {
    let meta = fs::metadata(path).with_context(|| format!("{} okunamadı", path.display()))?;
    if !meta.is_file() {
        bail!("{} bir dosya değil", path.display());
    }
    if meta.len() == 0 {
        bail!("boş dosya gönderilemez");
    }
    if meta.len() > MAX_DIRECT {
        bail!("dosya en fazla {} olabilir", human(MAX_DIRECT));
    }
    let name = safe_name(
        &path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
    );
    let mut h = Sha256::new();
    let mut f = File::open(path)?;
    let mut buf = vec![0u8; 256 * 1024];
    let mut total = 0u64;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        total += n as u64;
    }
    if total != meta.len() {
        bail!("dosya okunurken değişti");
    }
    Ok(Prepared {
        fid: new_id(),
        path: path.to_path_buf(),
        name,
        size: total,
        sha256: h.finalize().into(),
        kind,
        ttl_s,
    })
}

/// Karşıdan gelen dosya adını güvenli hale getirir: yalnızca son bileşen, yol ve
/// denetim karakterleri yok, başta nokta yok, en çok [`MAX_FILE_NAME`] bayt.
pub fn safe_name(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let mut s: String = base
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .collect();
    s = s.trim().trim_start_matches('.').trim().to_string();
    while s.len() > MAX_FILE_NAME {
        s.pop();
    }
    if s.is_empty() {
        "dosya".into()
    } else {
        s
    }
}

/// `dir` içinde var olmayan bir ad: `ad.uzantı`, `ad (1).uzantı`, …
pub fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let p = dir.join(name);
    if !p.exists() && !part_of(&p).exists() {
        return p;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (name.to_string(), String::new()),
    };
    for i in 1.. {
        let p = dir.join(format!("{stem} ({i}){ext}"));
        if !p.exists() && !part_of(&p).exists() {
            return p;
        }
    }
    unreachable!()
}

fn part_of(dest: &Path) -> PathBuf {
    let mut s = dest.as_os_str().to_owned();
    s.push(".part");
    PathBuf::from(s)
}

pub fn human(n: u64) -> String {
    const U: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", U[i])
    }
}

pub fn reason_text(r: CancelReason) -> &'static str {
    match r {
        CancelReason::User => "iptal edildi",
        CancelReason::Refused => "reddedildi",
        CancelReason::TooLarge => "boyut sınırı (relay yolunda en çok 50 MB)",
        CancelReason::Corrupt => "dosya bozuk geldi (özet tutmadı)",
        CancelReason::Protocol => "aktarım hatası",
        CancelReason::Other(_) => "bilinmeyen sebep",
    }
}

/// Yürütücünün yapacağı iş.
#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Send(Vec<u8>),
    Emit(SessionEvent),
}

struct Out {
    p: Prepared,
    file: Option<File>,
    sent: u64,
    acked: u64,
    done_sent: bool,
    shown_pct: u64,
}

struct In {
    name: String,
    size: u64,
    sha256: [u8; 32],
    kind: FileKind,
    /// Kabul edildiyse: hedef, `.part` dosyası, özet, yazılan.
    rx: Option<(PathBuf, File, Sha256, u64)>,
    shown_pct: u64,
}

#[derive(Default)]
pub struct Transfers {
    out: HashMap<FileId, Out>,
    inc: HashMap<FileId, In>,
    on_relay: bool,
    acts: Vec<Action>,
}

impl Transfers {
    pub fn new(on_relay: bool) -> Self {
        Self {
            on_relay,
            ..Self::default()
        }
    }

    fn limit(&self) -> u64 {
        if self.on_relay {
            MAX_RELAY
        } else {
            MAX_DIRECT
        }
    }

    pub fn take(&mut self) -> Vec<Action> {
        std::mem::take(&mut self.acts)
    }

    fn send(&mut self, m: FileMsg) {
        self.acts.push(Action::Send(AppMsg::File(m).encode()));
    }

    fn emit(&mut self, e: SessionEvent) {
        self.acts.push(Action::Emit(e));
    }

    fn fail(&mut self, fid: FileId, incoming: bool, reason: impl Into<String>) {
        self.emit(SessionEvent::FileFailed {
            fid,
            incoming,
            reason: reason.into(),
        });
    }

    /// Hazırlanan dosyayı teklif eder.
    pub fn offer(&mut self, p: Prepared) -> Result<()> {
        if self.out.len() >= MAX_ACTIVE {
            bail!("aynı anda en çok {MAX_ACTIVE} dosya gönderilebilir");
        }
        if p.size > self.limit() {
            bail!(
                "bağlantı relay üzerinden; bu yolda dosya en fazla {} olabilir",
                human(MAX_RELAY)
            );
        }
        self.send(FileMsg::Offer {
            fid: p.fid,
            size: p.size,
            sha256: p.sha256,
            kind: p.kind,
            ttl_s: p.ttl_s,
            name: p.name.clone(),
        });
        self.emit(SessionEvent::FileSending {
            fid: p.fid,
            name: p.name.clone(),
            size: p.size,
            kind: p.kind,
        });
        self.out.insert(
            p.fid,
            Out {
                p,
                file: None,
                sent: 0,
                acked: 0,
                done_sent: false,
                shown_pct: 0,
            },
        );
        Ok(())
    }

    /// Gelen teklifi `dest`'e kaydetmek üzere kabul eder.
    pub fn accept(&mut self, fid: FileId, dest: &Path) -> Result<()> {
        let t = self
            .inc
            .get_mut(&fid)
            .context("böyle bir dosya teklifi yok")?;
        anyhow::ensure!(t.rx.is_none(), "zaten kabul edildi");
        let part = part_of(dest);
        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&part)
            .with_context(|| format!("{} oluşturulamadı", part.display()))?;
        t.rx = Some((dest.to_path_buf(), file, Sha256::new(), 0));
        self.send(FileMsg::Accept { fid, accept: true });
        Ok(())
    }

    pub fn reject(&mut self, fid: FileId) {
        if self.inc.remove(&fid).is_some() {
            self.send(FileMsg::Accept { fid, accept: false });
            self.fail(fid, true, "reddettin");
        }
    }

    /// Kullanıcı vazgeçti (gönderen ya da alan taraf).
    pub fn cancel(&mut self, fid: FileId) {
        if self.out.remove(&fid).is_some() {
            self.send(FileMsg::Cancel {
                fid,
                reason: CancelReason::User,
            });
            self.fail(fid, false, "iptal ettin");
        } else if let Some(t) = self.inc.remove(&fid) {
            drop_part(&t);
            self.send(FileMsg::Cancel {
                fid,
                reason: CancelReason::User,
            });
            self.fail(fid, true, "iptal ettin");
        }
    }

    /// Yol relay'e geçti ya da relay'den çıktı.
    pub fn set_relay(&mut self, on: bool) {
        self.on_relay = on;
        if !on {
            return;
        }
        let big_out: Vec<FileId> = self
            .out
            .iter()
            .filter(|(_, o)| o.p.size > MAX_RELAY)
            .map(|(f, _)| *f)
            .collect();
        let big_in: Vec<FileId> = self
            .inc
            .iter()
            .filter(|(_, t)| t.size > MAX_RELAY)
            .map(|(f, _)| *f)
            .collect();
        for fid in big_out {
            self.out.remove(&fid);
            self.send(FileMsg::Cancel {
                fid,
                reason: CancelReason::TooLarge,
            });
            self.fail(fid, false, reason_text(CancelReason::TooLarge));
        }
        for fid in big_in {
            if let Some(t) = self.inc.remove(&fid) {
                drop_part(&t);
            }
            self.send(FileMsg::Cancel {
                fid,
                reason: CancelReason::TooLarge,
            });
            self.fail(fid, true, reason_text(CancelReason::TooLarge));
        }
    }

    /// Oturum bitti: yarım kalanlar temizlenir.
    pub fn close(&mut self) {
        let outs: Vec<FileId> = self.out.keys().copied().collect();
        for fid in outs {
            self.out.remove(&fid);
            self.fail(fid, false, "bağlantı koptu");
        }
        let ins: Vec<FileId> = self.inc.keys().copied().collect();
        for fid in ins {
            if let Some(t) = self.inc.remove(&fid) {
                drop_part(&t);
            }
            self.fail(fid, true, "bağlantı koptu");
        }
    }

    pub fn is_idle(&self) -> bool {
        self.out.is_empty() && self.inc.is_empty()
    }

    /// Karşıdan gelen dosya mesajı.
    pub fn on_msg(&mut self, m: FileMsg) {
        match m {
            FileMsg::Offer {
                fid,
                size,
                sha256,
                kind,
                ttl_s,
                name,
            } => {
                if self.inc.contains_key(&fid) {
                    return;
                }
                let refuse = if self.inc.len() >= MAX_ACTIVE {
                    Some(CancelReason::Refused)
                } else if size == 0 || size > self.limit() {
                    Some(CancelReason::TooLarge)
                } else {
                    None
                };
                let name = safe_name(&name);
                if let Some(r) = refuse {
                    self.send(FileMsg::Cancel { fid, reason: r });
                    self.fail(fid, true, format!("{name}: {}", reason_text(r)));
                    return;
                }
                self.inc.insert(
                    fid,
                    In {
                        name: name.clone(),
                        size,
                        sha256,
                        kind,
                        rx: None,
                        shown_pct: 0,
                    },
                );
                self.emit(SessionEvent::FileOffered {
                    fid,
                    name,
                    size,
                    kind,
                    ttl_s,
                });
            }
            FileMsg::Accept { fid, accept } => {
                if !self.out.contains_key(&fid) {
                    return;
                }
                if !accept {
                    self.out.remove(&fid);
                    self.fail(fid, false, "karşı taraf reddetti");
                    return;
                }
                let opened = self.out.get(&fid).map(|o| File::open(&o.p.path));
                match opened {
                    Some(Ok(f)) => {
                        if let Some(o) = self.out.get_mut(&fid) {
                            o.file = Some(f);
                        }
                        self.pump(fid);
                    }
                    _ => self.abort_out(fid, CancelReason::Protocol, "dosya açılamadı"),
                }
            }
            FileMsg::Progress { fid, received } => {
                let Some(o) = self.out.get_mut(&fid) else {
                    return;
                };
                if received > o.sent || received < o.acked {
                    self.abort_out(fid, CancelReason::Protocol, "aktarım hatası");
                    return;
                }
                o.acked = received;
                let (size, done_sent) = (o.p.size, o.done_sent);
                let pct = received * 100 / size;
                if pct > o.shown_pct || received == size {
                    o.shown_pct = pct;
                    self.emit(SessionEvent::FileProgress {
                        fid,
                        incoming: false,
                        done: received,
                        size,
                    });
                }
                if received == size && done_sent {
                    let o = self.out.remove(&fid).expect("var");
                    self.emit(SessionEvent::FileDone {
                        fid,
                        incoming: false,
                        name: o.p.name,
                        path: None,
                    });
                } else {
                    self.pump(fid);
                }
            }
            FileMsg::Chunk { fid, offset, data } => self.on_chunk(fid, offset, &data),
            FileMsg::Done { fid } => self.on_done(fid),
            FileMsg::Cancel { fid, reason } => {
                if self.out.remove(&fid).is_some() {
                    self.fail(fid, false, format!("karşı taraf: {}", reason_text(reason)));
                } else if let Some(t) = self.inc.remove(&fid) {
                    drop_part(&t);
                    self.fail(fid, true, format!("karşı taraf: {}", reason_text(reason)));
                }
            }
        }
    }

    fn abort_out(&mut self, fid: FileId, reason: CancelReason, text: &str) {
        self.out.remove(&fid);
        self.send(FileMsg::Cancel { fid, reason });
        self.fail(fid, false, text);
    }

    fn abort_in(&mut self, fid: FileId, reason: CancelReason, text: &str) {
        if let Some(t) = self.inc.remove(&fid) {
            drop_part(&t);
        }
        self.send(FileMsg::Cancel { fid, reason });
        self.fail(fid, true, text);
    }

    /// Pencere elverdiğince parça gönderir; hepsi gidince `FILE_DONE`.
    fn pump(&mut self, fid: FileId) {
        let mut buf = vec![0u8; CHUNK];
        loop {
            let Some(o) = self.out.get_mut(&fid) else {
                return;
            };
            if o.sent == o.p.size {
                if !o.done_sent {
                    o.done_sent = true;
                    self.send(FileMsg::Done { fid });
                }
                return;
            }
            if o.sent - o.acked >= WINDOW {
                return;
            }
            let Some(f) = o.file.as_mut() else {
                return;
            };
            let want = (o.p.size - o.sent).min(CHUNK as u64) as usize;
            let read = f
                .seek(SeekFrom::Start(o.sent))
                .and_then(|_| f.read_exact(&mut buf[..want]));
            if read.is_err() {
                self.abort_out(fid, CancelReason::Protocol, "dosya okunamadı (değişti mi?)");
                return;
            }
            let offset = o.sent;
            o.sent += want as u64;
            self.send(FileMsg::Chunk {
                fid,
                offset,
                data: buf[..want].to_vec(),
            });
        }
    }

    fn on_chunk(&mut self, fid: FileId, offset: u64, data: &[u8]) {
        let Some(t) = self.inc.get_mut(&fid) else {
            return;
        };
        let Some((_, file, hasher, written)) = t.rx.as_mut() else {
            self.abort_in(fid, CancelReason::Protocol, "aktarım hatası");
            return;
        };
        if offset != *written || *written + data.len() as u64 > t.size {
            self.abort_in(fid, CancelReason::Protocol, "aktarım hatası");
            return;
        }
        if file.write_all(data).is_err() {
            self.abort_in(
                fid,
                CancelReason::Refused,
                "dosyaya yazılamadı (yer var mı?)",
            );
            return;
        }
        hasher.update(data);
        *written += data.len() as u64;
        let (done, size) = (*written, t.size);
        let pct = done * 100 / size;
        let show = pct > t.shown_pct || done == size;
        if show {
            t.shown_pct = pct;
        }
        // Son parçanın onayı, özet doğrulandıktan sonra (`on_done`) gider: gönderen
        // başarıyı ancak alıcı doğrulayınca görür.
        if done < size {
            self.send(FileMsg::Progress {
                fid,
                received: done,
            });
        }
        if show {
            self.emit(SessionEvent::FileProgress {
                fid,
                incoming: true,
                done,
                size,
            });
        }
    }

    fn on_done(&mut self, fid: FileId) {
        let Some(mut t) = self.inc.remove(&fid) else {
            return;
        };
        let Some((dest, mut file, hasher, written)) = t.rx.take() else {
            self.send(FileMsg::Cancel {
                fid,
                reason: CancelReason::Protocol,
            });
            self.fail(fid, true, "aktarım hatası");
            return;
        };
        let part = part_of(&dest);
        let ok = written == t.size && <[u8; 32]>::from(hasher.finalize()) == t.sha256;
        let flushed = file.flush().and_then(|_| file.sync_all()).is_ok();
        drop(file);
        if !ok || !flushed {
            let _ = fs::remove_file(&part);
            let r = if ok {
                CancelReason::Refused
            } else {
                CancelReason::Corrupt
            };
            self.send(FileMsg::Cancel { fid, reason: r });
            self.fail(fid, true, reason_text(r));
            return;
        }
        // Hedef bu arada oluştuysa üzerine yazılmaz.
        let dest = if dest.exists() {
            unique_path(dest.parent().unwrap_or(Path::new(".")), &t.name)
        } else {
            dest
        };
        if fs::rename(&part, &dest).is_err() {
            let _ = fs::remove_file(&part);
            self.fail(fid, true, "dosya kaydedilemedi");
            return;
        }
        let _ = t.kind;
        self.send(FileMsg::Progress {
            fid,
            received: t.size,
        });
        self.emit(SessionEvent::FileDone {
            fid,
            incoming: true,
            name: t.name,
            path: Some(dest),
        });
    }
}

fn drop_part(t: &In) {
    if let Some((dest, ..)) = &t.rx {
        let _ = fs::remove_file(part_of(dest));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("hop-files-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    /// İki `Transfers`'ı birbirine bağlar: biri ötekinin gönderdiklerini alır.
    fn pump(
        a: &mut Transfers,
        b: &mut Transfers,
        ev_a: &mut Vec<SessionEvent>,
        ev_b: &mut Vec<SessionEvent>,
    ) {
        for _ in 0..100_000 {
            let (xa, xb) = (a.take(), b.take());
            if xa.is_empty() && xb.is_empty() {
                return;
            }
            for x in xa {
                match x {
                    Action::Send(bytes) => match AppMsg::decode(&bytes).unwrap() {
                        AppMsg::File(m) => b.on_msg(m),
                        other => panic!("{other:?}"),
                    },
                    Action::Emit(e) => ev_a.push(e),
                }
            }
            for x in xb {
                match x {
                    Action::Send(bytes) => match AppMsg::decode(&bytes).unwrap() {
                        AppMsg::File(m) => a.on_msg(m),
                        other => panic!("{other:?}"),
                    },
                    Action::Emit(e) => ev_b.push(e),
                }
            }
        }
        panic!("bitmedi");
    }

    fn offered(ev: &[SessionEvent]) -> FileId {
        ev.iter()
            .find_map(|e| match e {
                SessionEvent::FileOffered { fid, .. } => Some(*fid),
                _ => None,
            })
            .expect("teklif")
    }

    #[test]
    fn transfer_end_to_end_with_window_and_integrity() {
        let d = tmp("e2e");
        let src = d.join("kaynak.bin");
        let data: Vec<u8> = (0..(CHUNK * 40 + 123))
            .map(|i| (i * 31 % 251) as u8)
            .collect();
        fs::write(&src, &data).unwrap();
        let p = prepare(&src, FileKind::File, 300).unwrap();
        assert_eq!(p.size, data.len() as u64);
        let (mut a, mut b) = (Transfers::new(false), Transfers::new(false));
        let (mut ea, mut eb) = (Vec::new(), Vec::new());
        a.offer(p).unwrap();
        // Kabul gelmeden parça gitmez.
        let first = a.take();
        assert_eq!(
            first
                .iter()
                .filter(|x| matches!(x, Action::Send(_)))
                .count(),
            1
        );
        for x in first {
            match x {
                Action::Send(bytes) => match AppMsg::decode(&bytes).unwrap() {
                    AppMsg::File(m) => b.on_msg(m),
                    _ => unreachable!(),
                },
                Action::Emit(e) => ea.push(e),
            }
        }
        let fid = offered(
            &b.take()
                .into_iter()
                .filter_map(|x| match x {
                    Action::Emit(e) => Some(e),
                    _ => None,
                })
                .collect::<Vec<_>>(),
        );
        let dest = d.join("indi").join("kaynak.bin");
        fs::create_dir_all(dest.parent().unwrap()).unwrap();
        b.accept(fid, &dest).unwrap();
        // Kabulden sonra gönderen en çok WINDOW kadar önde gider.
        let acc = b.take();
        for x in acc {
            if let Action::Send(bytes) = x {
                if let AppMsg::File(m) = AppMsg::decode(&bytes).unwrap() {
                    a.on_msg(m)
                }
            }
        }
        let burst = a.take();
        let chunks = burst
            .iter()
            .filter(|x| matches!(x, Action::Send(b) if b[1] == 3))
            .count();
        assert_eq!(chunks as u64, WINDOW / CHUNK as u64);
        for x in burst {
            match x {
                Action::Send(bytes) => match AppMsg::decode(&bytes).unwrap() {
                    AppMsg::File(m) => b.on_msg(m),
                    _ => unreachable!(),
                },
                Action::Emit(e) => ea.push(e),
            }
        }
        pump(&mut a, &mut b, &mut ea, &mut eb);
        assert_eq!(fs::read(&dest).unwrap(), data);
        assert!(!part_of(&dest).exists());
        assert!(eb.iter().any(|e| matches!(e, SessionEvent::FileDone { incoming: true, path: Some(p), .. } if *p == dest)));
        assert!(ea.iter().any(|e| matches!(
            e,
            SessionEvent::FileDone {
                incoming: false,
                ..
            }
        )));
        // İlerleme yüzde adımlarıyla (her parçada değil) bildirilir.
        let prog = eb
            .iter()
            .filter(|e| matches!(e, SessionEvent::FileProgress { .. }))
            .count();
        assert!((1..=101).contains(&prog), "{prog}");
        assert!(a.is_idle() && b.is_idle());
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn corrupt_reject_cancel_and_relay_limit() {
        let d = tmp("bad");
        let src = d.join("a.txt");
        fs::write(&src, vec![7u8; CHUNK + 5]).unwrap();
        // Bozuk: özet yanlış.
        let mut p = prepare(&src, FileKind::File, 0).unwrap();
        p.sha256[0] ^= 1;
        let (mut a, mut b) = (Transfers::new(false), Transfers::new(false));
        let (mut ea, mut eb) = (Vec::new(), Vec::new());
        a.offer(p).unwrap();
        pump(&mut a, &mut b, &mut ea, &mut eb);
        let fid = offered(&eb);
        let dest = d.join("a-indi.txt");
        b.accept(fid, &dest).unwrap();
        pump(&mut a, &mut b, &mut ea, &mut eb);
        assert!(!dest.exists() && !part_of(&dest).exists());
        assert!(eb.iter().any(|e| matches!(e, SessionEvent::FileFailed { incoming: true, reason, .. } if reason.contains("bozuk"))));
        assert!(ea.iter().any(|e| matches!(
            e,
            SessionEvent::FileFailed {
                incoming: false,
                ..
            }
        )));

        // Ret.
        let (mut ea, mut eb) = (Vec::new(), Vec::new());
        a.offer(prepare(&src, FileKind::File, 0).unwrap()).unwrap();
        pump(&mut a, &mut b, &mut ea, &mut eb);
        b.reject(offered(&eb));
        pump(&mut a, &mut b, &mut ea, &mut eb);
        assert!(ea.iter().any(
            |e| matches!(e, SessionEvent::FileFailed { reason, .. } if reason.contains("reddetti"))
        ));
        assert!(a.is_idle() && b.is_idle());

        // Relay yolunda sınır: teklif reddedilir (gönderen tarafta hata).
        let mut r = Transfers::new(true);
        let mut big = prepare(&src, FileKind::File, 0).unwrap();
        big.size = MAX_RELAY + 1;
        assert!(r.offer(big.clone()).is_err());
        // Alıcı relay'deyse büyük teklifi kendisi reddeder.
        let mut rb = Transfers::new(true);
        rb.on_msg(FileMsg::Offer {
            fid: big.fid,
            size: big.size,
            sha256: big.sha256,
            kind: FileKind::File,
            ttl_s: 0,
            name: "büyük".into(),
        });
        assert!(rb
            .take()
            .iter()
            .any(|x| matches!(x, Action::Send(b) if b[1] == 5)));
        // Aktarım sürerken relay'e düşülürse büyük aktarım iptal.
        let mut c = Transfers::new(false);
        c.offer(big).unwrap();
        c.take();
        c.set_relay(true);
        assert!(c.take().iter().any(|x| matches!(x, Action::Emit(SessionEvent::FileFailed { reason, .. }) if reason.contains("50 MB"))));
        assert!(c.is_idle());

        // Alıcı yarıda iptal eder: .part silinir, gönderen haber alır.
        let (mut ea, mut eb) = (Vec::new(), Vec::new());
        let mut a = Transfers::new(false);
        let mut b = Transfers::new(false);
        a.offer(prepare(&src, FileKind::File, 0).unwrap()).unwrap();
        pump(&mut a, &mut b, &mut ea, &mut eb);
        let fid = offered(&eb);
        let dest = d.join("yarim.txt");
        b.accept(fid, &dest).unwrap();
        assert!(part_of(&dest).exists());
        b.cancel(fid);
        pump(&mut a, &mut b, &mut ea, &mut eb);
        assert!(!part_of(&dest).exists() && !dest.exists());
        assert!(ea.iter().any(|e| matches!(
            e,
            SessionEvent::FileFailed {
                incoming: false,
                ..
            }
        )));
        // Oturum kopması da temizler.
        let mut x = Transfers::new(false);
        x.offer(prepare(&src, FileKind::File, 0).unwrap()).unwrap();
        x.take();
        x.close();
        assert!(x.is_idle());
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn names_are_sanitized_and_unique() {
        assert_eq!(safe_name("../../etc/passwd"), "passwd");
        assert_eq!(safe_name("C:\\Users\\x\\kötü.exe"), "kötü.exe");
        assert_eq!(safe_name(".gizli"), "gizli");
        assert_eq!(safe_name("a\u{0}b\nc"), "abc");
        assert_eq!(safe_name("..."), "dosya");
        assert_eq!(safe_name(""), "dosya");
        assert!(safe_name(&"ğ".repeat(300)).len() <= MAX_FILE_NAME);
        let d = tmp("uniq");
        assert_eq!(unique_path(&d, "a.txt"), d.join("a.txt"));
        fs::write(d.join("a.txt"), b"x").unwrap();
        assert_eq!(unique_path(&d, "a.txt"), d.join("a (1).txt"));
        fs::write(d.join("a (1).txt.part"), b"x").unwrap();
        assert_eq!(unique_path(&d, "a.txt"), d.join("a (2).txt"));
        assert_eq!(unique_path(&d, "README"), d.join("README"));
        assert_eq!(human(1536), "1.5 KB");
        assert!(prepare(&d, FileKind::File, 0).is_err(), "klasör");
        fs::write(d.join("bos"), b"").unwrap();
        assert!(prepare(&d.join("bos"), FileKind::File, 0).is_err(), "boş");
        fs::remove_dir_all(d).unwrap();
    }
}
