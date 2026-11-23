//! Nickname kuralları (`docs/FAZ2-PLAN.md` §3): `[a-z0-9_]{3,20}`.
//!
//! Büyük harf kabul edilip küçültülür (`Ali_42` → `ali_42`); karşılaştırma her zaman
//! küçük harfle yapılır. Başta/sonda boşluk atılır. Başka karakter yoktur — Unicode
//! benzer harflerle (`а` Kiril ↔ `a` Latin) kimlik taklidi böylece imkânsız.

pub const MIN_LEN: usize = 3;
pub const MAX_LEN: usize = 20;

/// Sunucu, yönetim ya da kimlik taklidi için kullanılabilecek, kimseye verilmeyen adlar.
const RESERVED: &[&str] = &[
    "admin",
    "administrator",
    "root",
    "system",
    "server",
    "hop",
    "hopserver",
    "support",
    "help",
    "official",
    "security",
    "moderator",
    "null",
    "undefined",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum NicknameError {
    #[error("nickname 3–20 karakter olmalı")]
    Length,
    #[error("nickname sadece a–z, 0–9 ve _ içerebilir")]
    Charset,
    #[error("bu nickname ayrılmış")]
    Reserved,
}

/// Kurallara uyuyorsa normalleştirilmiş (küçük harf) biçimi döner.
pub fn normalize(input: &str) -> Result<String, NicknameError> {
    let s = input.trim().to_ascii_lowercase();
    if !s
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        return Err(NicknameError::Charset);
    }
    if !(MIN_LEN..=MAX_LEN).contains(&s.len()) {
        return Err(NicknameError::Length);
    }
    if RESERVED.contains(&s.as_str()) {
        return Err(NicknameError::Reserved);
    }
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules() {
        assert_eq!(normalize("ali").unwrap(), "ali");
        assert_eq!(normalize("  Ali_42 ").unwrap(), "ali_42");
        assert_eq!(normalize("a".repeat(20).as_str()).unwrap().len(), 20);
        assert_eq!(normalize("ab"), Err(NicknameError::Length));
        assert_eq!(normalize(&"a".repeat(21)), Err(NicknameError::Length));
        assert_eq!(normalize(""), Err(NicknameError::Length));
        assert_eq!(normalize("ali veli"), Err(NicknameError::Charset));
        assert_eq!(normalize("ali-veli"), Err(NicknameError::Charset));
        assert_eq!(normalize("şahin"), Err(NicknameError::Charset));
        // Kiril "а" (U+0430): Latin "a" gibi görünür, reddedilir.
        assert_eq!(normalize("\u{430}li"), Err(NicknameError::Charset));
        assert_eq!(normalize("ADMIN"), Err(NicknameError::Reserved));
    }
}
