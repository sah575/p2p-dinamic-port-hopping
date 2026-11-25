//! QR ile eşleştirme (Faz 4.4, #26; protocol-v2 §4.2, `docs/FAZ4-PLAN.md` §4.4).
//!
//! Yan yanayken (ya da görüntülü konuşurken) iki kişinin birbirini **doğrulanmış** olarak
//! tek adımda eklemesi. Nickname ile arkadaşlık isteği ve güvenlik numarası karşılaştırma
//! aynen kalır; bu onların kısa yoludur.
//!
//! ```text
//! A: QR gösterir   hop2://pair?k=<A kimliği>&s=<sunucu>&p=<parmak izi>&t=<kod>&n=<nickname>
//! B: QR'ı okur     A'nın kimliğini QR'dan alır (sunucuya güvenmez), doğrulanmış kaydeder,
//!                  arkadaşlık isteğine kanıt ekler: HMAC-SHA256(kod, "hop/v2 pair" ‖ B kimliği)
//! A: istek gelir   kanıt geçerli bir koda uyuyorsa kodu harcar, isteği kendiliğinden kabul
//!                  eder, B'yi doğrulanmış kaydeder
//! ```
//!
//! - **Kod sunucuya gitmez**, yalnızca kanıt gider. Kanıt gönderenin kimliğine bağlıdır:
//!   sunucu (ya da isteği gören biri) onu kendi kimliğiyle kullanamaz.
//! - Kod tek kullanımlıktır ve 10 dk geçerlidir; QR'ı görüp önce davranan biri kodu
//!   harcayabilir: A'nın ekranında "X ile eşleşildi" bildirimi çıkar.
//! - QR'daki sunucu kendi sunucumuzdan farklıysa eşleştirme yapılmaz (başka sunucuya katılma
//!   ayrı ve bilinçli bir işlem olmalı).

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use data_encoding::{BASE64URL_NOPAD, HEXLOWER};
use hmac::{Hmac, Mac};
use hop_core::identity::PublicIdentity;
use sha2::Sha256;

/// Kodun geçerlilik süresi.
pub const OFFER_TTL: Duration = Duration::from_secs(600);
const SCHEME: &str = "hop2://pair?";
const PROOF_LABEL: &[u8] = b"hop/v2 pair";

/// QR'dan okunan eşleştirme daveti.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invite {
    pub identity: PublicIdentity,
    /// Sunucu `host:port`.
    pub server: String,
    pub pin: [u8; 32],
    pub token: [u8; 16],
    pub nickname: Option<String>,
}

/// Davet bağlantısı (QR'ın içeriği).
pub fn make_uri(
    identity: &PublicIdentity,
    server: &str,
    pin: &[u8; 32],
    token: &[u8; 16],
    nickname: Option<&str>,
) -> String {
    let mut s = format!(
        "{SCHEME}k={}&s={server}&p=sha256:{}&t={}",
        BASE64URL_NOPAD.encode(&identity.encode()),
        HEXLOWER.encode(pin),
        BASE64URL_NOPAD.encode(token),
    );
    if let Some(n) = nickname {
        s.push_str("&n=");
        s.push_str(n);
    }
    s
}

/// Davet bağlantısını çözer ve kimlik sertifikasını doğrular.
pub fn parse_uri(uri: &str) -> Result<Invite> {
    let q = uri
        .trim()
        .strip_prefix(SCHEME)
        .context("eşleştirme bağlantısı 'hop2://pair?' ile başlamalı")?;
    let (mut k, mut s, mut p, mut t, mut n) = (None, None, None, None, None);
    for part in q.split('&') {
        let (key, val) = part
            .split_once('=')
            .context("bozuk eşleştirme bağlantısı")?;
        ensure!(
            val.chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.:[]".contains(c)),
            "eşleştirme bağlantısında geçersiz karakter"
        );
        let slot = match key {
            "k" => &mut k,
            "s" => &mut s,
            "p" => &mut p,
            "t" => &mut t,
            "n" => &mut n,
            _ => continue, // ileriye uyumluluk
        };
        ensure!(
            slot.is_none(),
            "eşleştirme bağlantısında tekrar eden alan '{key}'"
        );
        *slot = Some(val.to_string());
    }
    let k = k.context("bağlantıda kimlik yok")?;
    let identity = PublicIdentity::decode(
        &BASE64URL_NOPAD
            .decode(k.as_bytes())
            .context("kimlik çözülemedi")?,
    )
    .map_err(|e| anyhow::anyhow!("kimlik çözülemedi: {e:?}"))?;
    identity
        .verify()
        .map_err(|e| anyhow::anyhow!("kimlik sertifikası geçersiz: {e:?}"))?;
    let pin = hop_proto::tls::parse_pin(&p.context("bağlantıda sunucu parmak izi yok")?)?;
    let token: [u8; 16] = BASE64URL_NOPAD
        .decode(t.context("bağlantıda kod yok")?.as_bytes())
        .ok()
        .and_then(|v| v.try_into().ok())
        .context("kod geçersiz")?;
    Ok(Invite {
        identity,
        server: s.context("bağlantıda sunucu yok")?,
        pin,
        token,
        nickname: n,
    })
}

/// İsteği gönderenin (QR'ı okuyanın) kanıtı.
pub fn proof(token: &[u8; 16], scanner: &PublicIdentity) -> [u8; 32] {
    let mut m =
        <Hmac<Sha256> as Mac>::new_from_slice(token).expect("HMAC her uzunlukta anahtar alır");
    m.update(PROOF_LABEL);
    m.update(&scanner.encode());
    m.finalize().into_bytes().into()
}

fn verify(token: &[u8; 16], scanner: &PublicIdentity, proof: &[u8]) -> bool {
    let mut m =
        <Hmac<Sha256> as Mac>::new_from_slice(token).expect("HMAC her uzunlukta anahtar alır");
    m.update(PROOF_LABEL);
    m.update(&scanner.encode());
    m.verify_slice(proof).is_ok() // sabit zamanlı
}

/// Gösterilmiş (henüz kullanılmamış) kodlar: `<klasör>/pair_offers`, satır başına
/// `kod_hex bitiş_ms`, 0600.
pub struct Offers {
    path: PathBuf,
}

impl Offers {
    pub fn new(home: &Path) -> Self {
        Self {
            path: home.join("pair_offers"),
        }
    }

    fn load(&self, now_ms: u64) -> Result<Vec<([u8; 16], u64)>> {
        let text = match fs::read_to_string(&self.path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e).context("eşleştirme kodları okunamadı"),
        };
        Ok(text
            .lines()
            .filter_map(|l| {
                let (t, e) = l.split_once(' ')?;
                let t: [u8; 16] = HEXLOWER.decode(t.as_bytes()).ok()?.try_into().ok()?;
                let e: u64 = e.parse().ok()?;
                (e > now_ms).then_some((t, e))
            })
            .collect())
    }

    fn save(&self, v: &[([u8; 16], u64)]) -> Result<()> {
        let body: String = v
            .iter()
            .map(|(t, e)| format!("{} {e}\n", HEXLOWER.encode(t)))
            .collect();
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
        }
        write_private(&self.path, body.as_bytes())
    }

    /// Yeni kod (süresi dolanlar temizlenir).
    pub fn create(&self, now_ms: u64) -> Result<([u8; 16], u64)> {
        let mut v = self.load(now_ms)?;
        let mut token = [0u8; 16];
        getrandom::fill(&mut token)
            .map_err(|e| anyhow::anyhow!("rastgele sayı üretilemedi: {e}"))?;
        let exp = now_ms + OFFER_TTL.as_millis() as u64;
        v.push((token, exp));
        self.save(&v)?;
        Ok((token, exp))
    }

    /// Kanıt geçerli bir koda uyuyorsa kodu harcar (`true`).
    pub fn take_matching(
        &self,
        scanner: &PublicIdentity,
        proof: &[u8],
        now_ms: u64,
    ) -> Result<bool> {
        let mut v = self.load(now_ms)?;
        let Some(i) = v.iter().position(|(t, _)| verify(t, scanner, proof)) else {
            return Ok(false);
        };
        v.remove(i);
        self.save(&v)?;
        Ok(true)
    }
}

fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    use std::io::Write;
    let tmp = path.with_extension("tmp");
    {
        let mut o = fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        let mut f = o
            .open(&tmp)
            .with_context(|| format!("{} yazılamadı", tmp.display()))?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path).with_context(|| format!("{} yazılamadı", path.display()))?;
    Ok(())
}

/// QR kodu, terminal için (Unicode yarım bloklar; koyu zemin varsayılmaz).
pub fn qr_text(uri: &str) -> Result<String> {
    use qrcode::render::unicode::Dense1x2;
    let code = qrcode::QrCode::new(uri.as_bytes()).context("QR kodu üretilemedi")?;
    Ok(code
        .render::<Dense1x2>()
        .dark_color(Dense1x2::Light)
        .light_color(Dense1x2::Dark)
        .quiet_zone(true)
        .build())
}

/// QR kodu, SVG (masaüstü arayüzü; `<img src="data:image/svg+xml,...">`).
pub fn qr_svg(uri: &str) -> Result<String> {
    use qrcode::render::svg;
    let code = qrcode::QrCode::new(uri.as_bytes()).context("QR kodu üretilemedi")?;
    Ok(code
        .render::<svg::Color<'_>>()
        .min_dimensions(240, 240)
        .quiet_zone(true)
        .build())
}

/// Davet bizim sunucumuz için mi?
pub fn check_server(inv: &Invite, server: &str, pin: &[u8; 32]) -> Result<()> {
    if inv.server != server || &inv.pin != pin {
        bail!(
            "QR başka bir sunucu için ({}); bu cihaz {server} sunucusunu kullanıyor",
            inv.server
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hop_core::identity::Identity;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("hop-pair-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn uri_roundtrip_and_validation() {
        let a = Identity::generate(1);
        let pin = [7u8; 32];
        let token = [9u8; 16];
        let uri = make_uri(a.public(), "188.132.198.43:443", &pin, &token, Some("ayse"));
        let inv = parse_uri(&uri).unwrap();
        assert_eq!(&inv.identity, a.public());
        assert_eq!(inv.server, "188.132.198.43:443");
        assert_eq!((inv.pin, inv.token), (pin, token));
        assert_eq!(inv.nickname.as_deref(), Some("ayse"));
        // IPv6 sunucu adresi de geçer.
        assert!(parse_uri(&make_uri(
            a.public(),
            "[2001:db8::1]:443",
            &pin,
            &token,
            None
        ))
        .is_ok());

        assert!(parse_uri("https://pair?k=x").is_err());
        assert!(
            parse_uri(&uri.replace("&t=", "&x=")).is_err(),
            "kod zorunlu"
        );
        assert!(
            parse_uri(&format!("{uri}&n=ikinci")).is_err(),
            "tekrar eden alan"
        );
        assert!(parse_uri(&uri.replace("ayse", "<script>")).is_err());
        // Kimlik bozulursa sertifika doğrulanmaz.
        let k = BASE64URL_NOPAD.encode(&a.public().encode());
        let mut bytes = a.public().encode();
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        let bad = uri.replace(&k, &BASE64URL_NOPAD.encode(&bytes));
        assert!(parse_uri(&bad).is_err());
    }

    #[test]
    fn proof_binds_token_and_scanner() {
        let home = tmp("offers");
        let offers = Offers::new(&home);
        let (token, _) = offers.create(1_000).unwrap();
        let b = Identity::generate(1);
        let eve = Identity::generate(1);
        let good = proof(&token, b.public());
        // Başka kimlikle aynı kanıt işe yaramaz (sunucu kanıtı görse de kullanamaz).
        assert!(!offers.take_matching(eve.public(), &good, 2_000).unwrap());
        // Yanlış kod.
        assert!(!offers
            .take_matching(b.public(), &proof(&[0; 16], b.public()), 2_000)
            .unwrap());
        // Doğru: bir kez.
        assert!(offers.take_matching(b.public(), &good, 2_000).unwrap());
        assert!(
            !offers.take_matching(b.public(), &good, 2_000).unwrap(),
            "tek kullanımlık"
        );
        // Süresi dolan kod.
        let (t2, exp) = offers.create(10_000).unwrap();
        assert!(!offers
            .take_matching(b.public(), &proof(&t2, b.public()), exp + 1)
            .unwrap());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(home.join("pair_offers"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn server_must_match() {
        let a = Identity::generate(1);
        let inv = parse_uri(&make_uri(
            a.public(),
            "1.2.3.4:443",
            &[1; 32],
            &[2; 16],
            None,
        ))
        .unwrap();
        assert!(check_server(&inv, "1.2.3.4:443", &[1; 32]).is_ok());
        assert!(check_server(&inv, "5.6.7.8:443", &[1; 32]).is_err());
        assert!(check_server(&inv, "1.2.3.4:443", &[3; 32]).is_err());
    }
}
