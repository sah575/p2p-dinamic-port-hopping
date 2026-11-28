//! Mesaj tipleri (`docs/FAZ2-PLAN.md` §6).
//!
//! Her mesaj bir JSON nesnesidir: `t` alanı tipi, isteğe bağlı `id` alanı istek/cevap
//! eşleştirmesini taşır. İkili alanlar base64url (dolgusuz) metindir.
//!
//! ```json
//! {"t":"hello","id":1,"identity":"…"}
//! {"t":"challenge","id":1,"nonce":"…"}
//! ```

use data_encoding::BASE64URL_NOPAD;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// base64url (dolgusuz) olarak taşınan ikili veri.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct B64(pub Vec<u8>);

impl Serialize for B64 {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&BASE64URL_NOPAD.encode(&self.0))
    }
}

impl<'de> Deserialize<'de> for B64 {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        BASE64URL_NOPAD
            .decode(s.as_bytes())
            .map(B64)
            .map_err(serde::de::Error::custom)
    }
}

/// `id` ile sarılmış mesaj.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope<T> {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    #[serde(flatten)]
    pub body: T,
}

impl<T> Envelope<T> {
    pub fn new(id: Option<u64>, body: T) -> Self {
        Self { id, body }
    }
}

/// `signal` içeriğinin en fazla boyutu.
pub const MAX_SIGNAL_BYTES: usize = 4 * 1024;

/// İstemciden sunucuya.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ClientMsg {
    /// Kimlik: `PublicIdentity` (136 bayt). Sertifika sunucuda doğrulanır.
    Hello {
        identity: B64,
    },
    /// `Ed25519(auth::auth_message(sunucu_parmak_izi, nonce))`.
    Auth {
        sig: B64,
    },
    /// Hesap aç. Kapalı sunucuda davet kodu zorunlu. `nickname` isteğe bağlı; alınmışsa
    /// hesap açılmaz ve davet kodu harcanmaz.
    Register {
        invite: Option<String>,
        #[serde(default)]
        nickname: Option<String>,
    },
    /// Nickname ata ya da değiştir (eskisi 30 gün başkasına verilmez).
    SetNickname {
        nickname: String,
    },
    /// Nickname ile kişi ara → `found` ya da `not_found` hatası.
    Lookup {
        nickname: String,
    },
    /// Arkadaşlık isteği (`to` = peer_id, `lookup` ile bulunur). Karşı taraf da istek
    /// göndermişse doğrudan arkadaş olunur (`friend_added`).
    FriendRequest {
        to: String,
        /// QR eşleştirme kanıtı (Faz 4.4): `HMAC(tek kullanımlık kod, gönderenin kimliği)`,
        /// en çok 64 bayt. Sunucu yalnızca karşı tarafa iletir (saklamaz). Eski sunucu ve
        /// istemciler alanı yok sayar.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proof: Option<B64>,
    },
    /// Bekleyen gelen ve giden istekler → `requests_list`.
    Requests,
    /// Gelen isteği kabul et ya da reddet. Ret karşı tarafa bildirilmez.
    Respond {
        from: String,
        accept: bool,
    },
    /// Arkadaş listesi → `friends_list`.
    Friends,
    /// Çevrimiçi bir arkadaşa opak veri (Noise el sıkışması, adaylar). Sunucu içeriği
    /// okuyamaz; en fazla [`MAX_SIGNAL_BYTES`]. → `ok` ya da hata.
    Signal {
        to: String,
        blob: B64,
    },
    /// coturn REST kimlik bilgisi → `turn_credentials`. En az bir arkadaş gerekir.
    TurnCredentials,
    /// Kendi hesabını sil → `account_deleted`, ardından sunucu bağlantıyı kapatır. Hesap,
    /// arkadaşlıklar ve bekleyen istekler (iki yönde) silinir; nickname 30 gün başkasına
    /// verilmez (aynı kimlik geri alabilir). Çevrimiçi arkadaşlara `presence {online:false}`
    /// gider. Hesap zaten yoksa da `account_deleted` döner (yeniden denemek güvenli).
    DeleteAccount,
    Ping,
    /// Push jetonu (Faz 6.6, K24): sunucu, bu hesap çevrimdışıyken bir arkadaşı `wake`
    /// isterse bu jetona içeriksiz "uyan" bildirimi gönderir. `token: None` siler. Jeton
    /// hesap silinince silinir. → `ok`.
    SetPushToken {
        platform: String,
        token: Option<String>,
    },
    /// Çevrimdışı bir arkadaşı uyandır (kuyrukta mesaj var). Sunucu yalnızca arkadaşlar
    /// arasında ve hız sınırıyla iletir; bildirimde gönderen bile yazmaz. → `woken`.
    Wake {
        to: String,
    },
}

/// `set_push_token` jetonunun en büyük boyu.
pub const MAX_PUSH_TOKEN: usize = 4096;

/// Sunucudan istemciye.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ServerMsg {
    Challenge {
        nonce: B64,
    },
    Welcome {
        peer_id: String,
        registered: bool,
        nickname: Option<String>,
        /// Sunucunun önerdiği STUN adresleri (`ip:port`), NAT tespiti için. Aynı IP'de iki
        /// farklı port olmalı (coturn + hop-server). Eski sunucularda boş.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        stun: Vec<String>,
    },
    Registered {
        peer_id: String,
        nickname: Option<String>,
    },
    /// Normalleştirilmiş (küçük harf) nickname.
    NicknameSet {
        nickname: String,
    },
    /// `lookup` sonucu. `identity`: `PublicIdentity` (136 bayt); istemci doğrular ve
    /// `peer_id`'nin ondan türediğini kontrol eder.
    Found {
        nickname: String,
        peer_id: String,
        identity: B64,
    },
    /// İstek kaydedildi; karşı taraf kabul edince `friend_added` gelir.
    RequestSent {
        to: String,
    },
    /// Bildirim (`id` yok): biri arkadaşlık isteği gönderdi.
    FriendRequestIn {
        from: PeerInfo,
        /// İstekle gelen QR eşleştirme kanıtı (yalnızca çevrimiçiyken iletilir).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proof: Option<B64>,
    },
    RequestsList {
        incoming: Vec<PeerInfo>,
        outgoing: Vec<PeerInfo>,
    },
    /// Arkadaşlık kuruldu (kabul eden tarafa cevap, gönderene bildirim). İstemci kimliği
    /// doğrulayıp kişi listesine sabitler (TOFU).
    FriendAdded {
        friend: Friend,
    },
    FriendsList {
        friends: Vec<Friend>,
    },
    /// Bildirim: bir arkadaş çevrimiçi oldu ya da çıktı. Yalnızca arkadaşlara gider.
    Presence {
        peer_id: String,
        online: bool,
    },
    /// Bildirim: bir arkadaştan sinyal.
    SignalIn {
        from: String,
        blob: B64,
    },
    /// TURN kimlik bilgisi (RFC 8489 uzun süreli kimlik bilgisi, coturn `use-auth-secret`):
    /// `username = "<bitiş_unix>:<peer_id>"`, `password = base64(HMAC-SHA1(sır, username))`.
    TurnCredentials {
        username: String,
        password: String,
        /// Saniye cinsinden geçerlilik.
        ttl: u64,
        /// ör. `turn:188.132.198.43:3478?transport=udp`
        urls: Vec<String>,
    },
    /// `delete_account` cevabı; sunucu ardından bağlantıyı kapatır.
    AccountDeleted,
    /// `wake` sonucu: `sent` (bildirim gönderildi), `online` (zaten çevrimiçi, gerek yok),
    /// `no_token` (jetonu yok), `unavailable` (sunucuda push kapalı), `rate_limited`.
    Woken {
        status: String,
    },
    /// Cevabı olmayan isteklerin onayı (ör. ret, sinyal).
    Ok,
    Pong,
    Error {
        code: ErrorCode,
        msg: String,
    },
}

/// Bir hesabın gösterilen bilgileri. `identity`: `PublicIdentity` (136 bayt).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerInfo {
    pub peer_id: String,
    pub nickname: Option<String>,
    pub identity: B64,
    /// İsteğin ya da arkadaşlığın zamanı (Unix saniye).
    pub since: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Friend {
    #[serde(flatten)]
    pub info: PeerInfo,
    pub online: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// Mesaj ayrıştırılamadı ya da bu durumda geçersiz.
    BadRequest,
    /// Kimlik doğrulama başarısız ya da henüz yapılmadı.
    Unauthorized,
    /// Bu işlem için hesap gerekli.
    NotRegistered,
    AlreadyRegistered,
    /// Davet kodu geçersiz, kullanılmış ya da süresi dolmuş.
    InvalidInvite,
    /// Nickname kurallara uymuyor (`[a-z0-9_]{3,20}`, ayrılmış değil).
    InvalidNickname,
    /// Nickname başkasında ya da 30 günlük bekletmede.
    NicknameTaken,
    NotFound,
    AlreadyFriends,
    /// Bekleyen giden istek sınırı (50) doldu.
    TooManyPending,
    /// Aynı hesap başka bir bağlantıdan girdi; bu bağlantı kapatılıyor.
    SessionReplaced,
    /// Bu işlem yalnızca arkadaşlar arasında yapılabilir.
    NotFriends,
    /// Alıcı çevrimiçi değil.
    PeerOffline,
    /// Alıcının kuyruğu dolu; biraz sonra tekrar denenmeli.
    PeerBusy,
    /// Bu sunucuda bu hizmet yok (ör. TURN ayarlanmamış).
    Unavailable,
    RateLimited,
    Internal,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_shape() {
        let m = Envelope::new(
            Some(7),
            ClientMsg::Hello {
                identity: B64(vec![1, 2, 3]),
            },
        );
        let s = serde_json::to_string(&m).unwrap();
        assert_eq!(s, r#"{"id":7,"t":"hello","identity":"AQID"}"#);
        let back: Envelope<ClientMsg> = serde_json::from_str(&s).unwrap();
        assert_eq!(back, m);

        let ping: Envelope<ClientMsg> = serde_json::from_str(r#"{"t":"ping"}"#).unwrap();
        assert_eq!(ping, Envelope::new(None, ClientMsg::Ping));

        let e = Envelope::new(
            None,
            ServerMsg::Error {
                code: ErrorCode::InvalidInvite,
                msg: "x".into(),
            },
        );
        assert_eq!(
            serde_json::to_string(&e).unwrap(),
            r#"{"t":"error","code":"invalid_invite","msg":"x"}"#
        );
    }

    #[test]
    fn register_nickname_is_optional() {
        let r: Envelope<ClientMsg> =
            serde_json::from_str(r#"{"t":"register","invite":"AAAA"}"#).unwrap();
        assert_eq!(
            r.body,
            ClientMsg::Register {
                invite: Some("AAAA".into()),
                nickname: None
            }
        );
        let l: Envelope<ClientMsg> =
            serde_json::from_str(r#"{"id":3,"t":"lookup","nickname":"ali"}"#).unwrap();
        assert_eq!(
            l.body,
            ClientMsg::Lookup {
                nickname: "ali".into()
            }
        );
        let s = serde_json::to_string(&ClientMsg::SetNickname {
            nickname: "ali".into(),
        })
        .unwrap();
        assert_eq!(s, r#"{"t":"set_nickname","nickname":"ali"}"#);
        assert_eq!(
            serde_json::to_string(&ClientMsg::DeleteAccount).unwrap(),
            r#"{"t":"delete_account"}"#
        );
        assert_eq!(
            serde_json::to_string(&Envelope::new(Some(4), ServerMsg::AccountDeleted)).unwrap(),
            r#"{"id":4,"t":"account_deleted"}"#
        );
    }

    #[test]
    fn rejects_garbage() {
        assert!(serde_json::from_str::<Envelope<ClientMsg>>(r#"{"t":"nope"}"#).is_err());
        assert!(serde_json::from_str::<Envelope<ClientMsg>>(r#"{"t":"hello"}"#).is_err());
        assert!(
            serde_json::from_str::<Envelope<ClientMsg>>(r#"{"t":"hello","identity":"!!"}"#)
                .is_err()
        );
    }
}
